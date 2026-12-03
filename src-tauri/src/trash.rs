use crate::summary_read::Customer;
use rusqlite::{params, Connection, Result, Row};
use std::num::NonZeroU32;

pub(crate) fn sync_customer_trash(
    tx: &Connection,
    customer_id: i64,
    now: &str,
) -> rusqlite::Result<()> {
    let should_trash: bool = tx.query_row(
        "SELECT COALESCE(SUM(CASE WHEN paid = 0 THEN amount ELSE 0 END), 0) <= 0
         AND COALESCE(MAX(paid), 0) = 1 FROM debts WHERE customer_id = ?1",
        [customer_id],
        |row| row.get(0),
    )?;
    if should_trash {
        tx.execute(
            "UPDATE customers SET trashed_at = ?1, updated_at = ?1
             WHERE id = ?2 AND trashed_at IS NULL",
            params![now, customer_id],
        )?;
    } else {
        tx.execute(
            "UPDATE customers SET trashed_at = NULL, updated_at = ?1
             WHERE id = ?2 AND trashed_at IS NOT NULL",
            params![now, customer_id],
        )?;
    }
    Ok(())
}

pub(crate) struct Filter<'a> {
    pub query: &'a str,
    pub page: u32,
    pub size: NonZeroU32,
    pub sort: &'a str,
    /// Inclusive cutoff in local shop time, computed 60 days before the read.
    pub paid_since: &'a str,
}

pub(crate) struct TrashSummary {
    pub total_paid: i64,
    pub customer_count: i64,
    pub customers: Vec<Customer>,
    pub page: u32,
    pub size: u32,
    pub total_pages: i64,
}

const ELIGIBLE: &str = "
    WITH recent AS (
        SELECT customer_id, SUM(amount) AS balance
        FROM debts WHERE paid = 1 AND paid_at >= ?1
        GROUP BY customer_id
    ), filtered AS (
        SELECT c.*, recent.balance FROM customers c JOIN recent ON recent.customer_id = c.id
        WHERE c.name LIKE ?2 OR COALESCE(c.parent_name, '') LIKE ?2
    )";

pub(crate) fn search(db: &mut Connection, filter: Filter<'_>) -> Result<TrashSummary> {
    let trim = |character: char| character <= ' ';
    let pattern = format!("%{}%", filter.query.trim_matches(trim));
    let sort = filter.sort.trim_matches(trim);
    let order = if sort.eq_ignore_ascii_case("amountAsc") || sort.eq_ignore_ascii_case("dateAsc") {
        "balance ASC"
    } else {
        "balance DESC"
    };
    let size = filter.size.get();
    let offset = i64::try_from(u64::from(filter.page) * u64::from(size))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let tx = db.transaction()?;
    // Java displays all recent payments in the total even when filtering the list.
    let total_paid = tx.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM debts WHERE paid = 1 AND paid_at >= ?1",
        [filter.paid_since],
        |row| row.get(0),
    )?;
    let customer_count: i64 = tx.query_row(
        &format!("{ELIGIBLE} SELECT COUNT(*) FROM filtered"),
        params![filter.paid_since, pattern],
        |row| row.get(0),
    )?;
    let customers = {
        let mut statement = tx.prepare(&format!(
            "{ELIGIBLE} SELECT f.*, EXISTS(
                SELECT 1 FROM debts d WHERE d.customer_id = f.id AND d.debt_type = 'COMPANY'
             ) AS company FROM filtered f
             ORDER BY {order}, trashed_at DESC, id ASC
             LIMIT ?3 OFFSET ?4"
        ))?;
        let rows = statement.query_map(
            params![filter.paid_since, pattern, size, offset],
            read_customer,
        )?;
        rows.collect::<Result<Vec<_>>>()?
    };
    tx.commit()?;
    Ok(TrashSummary {
        total_paid,
        customer_count,
        customers,
        page: filter.page,
        size,
        total_pages: customer_count / i64::from(size)
            + i64::from(customer_count % i64::from(size) > 0),
    })
}

fn read_customer(row: &Row<'_>) -> Result<Customer> {
    Ok(Customer {
        id: row.get("id")?,
        name: row.get("name")?,
        parent_name: row.get("parent_name")?,
        note: row.get("note")?,
        company: row.get("company")?,
        balance: row.get("balance")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        trashed: row.get::<_, Option<String>>("trashed_at")?.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, parent_name, trashed_at, created_at, updated_at)
             VALUES (1, 'Bình', 'Xưởng A', '2026-02-02T10:00:00', '2026-01-01', '2026-02-02'),
                    (2, 'An', NULL, NULL, '2026-01-01', '2026-02-01'),
                    (3, 'Cường', NULL, '2025-12-30T10:00:00', '2025-12-29', '2025-12-30'),
                    (4, 'Dũng', NULL, '2026-02-03T10:00:00', '2026-01-01', '2026-02-03');
             INSERT INTO debts (customer_id, debt_type, amount, paid, paid_at, occurred_at, created_at, updated_at)
             VALUES (1, 'PERSONAL', 100000, 1, '2026-02-02T10:00:00', '2026-01-01', '2026-01-01', '2026-02-02'),
                    (2, 'PERSONAL', 200000, 1, '2026-02-01T10:00:00', '2026-01-01', '2026-01-01', '2026-02-01'),
                    (2, 'COMPANY', 300000, 0, NULL, '2026-02-01', '2026-02-01', '2026-02-01'),
                    (3, 'PERSONAL', 400000, 1, '2025-12-31T23:59:59', '2025-12-29', '2025-12-29', '2025-12-31'),
                    (4, 'PERSONAL', 100000, 1, '2026-01-01T00:00:00', '2026-01-01', '2026-01-01', '2026-01-01');",
        ).unwrap();
        db
    }

    fn filter() -> Filter<'static> {
        Filter {
            query: "",
            page: 0,
            size: NonZeroU32::new(20).unwrap(),
            sort: "amountDesc",
            paid_since: "2026-01-01T00:00:00",
        }
    }

    #[test]
    fn trash_uses_recent_paid_debt_not_customer_flag_and_cutoff_is_inclusive() {
        let mut db = fixture();
        let page = search(&mut db, filter()).unwrap();
        assert_eq!(page.total_paid, 400_000);
        assert_eq!(page.customer_count, 3);
        assert_eq!(
            page.customers.iter().map(|c| c.id).collect::<Vec<_>>(),
            [2, 4, 1]
        );
        assert!(!page.customers[0].trashed);
        assert!(page.customers[0].company);
        assert_eq!(page.customers[0].balance, 200_000);
    }

    #[test]
    fn query_filter_keeps_total_and_paging_uses_stable_tiebreakers() {
        let mut db = fixture();
        let page = search(
            &mut db,
            Filter {
                query: "  Xưởng ",
                ..filter()
            },
        )
        .unwrap();
        assert_eq!(page.total_paid, 400_000);
        assert_eq!(page.customer_count, 1);
        assert_eq!(page.customers[0].id, 1);

        let page = search(
            &mut db,
            Filter {
                sort: "dateAsc",
                page: 1,
                size: NonZeroU32::new(1).unwrap(),
                ..filter()
            },
        )
        .unwrap();
        assert_eq!((page.page, page.size, page.total_pages), (1, 1, 3));
        assert_eq!(page.customers[0].id, 1);
    }
}
