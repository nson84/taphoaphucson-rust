use rusqlite::{params, Connection, Result, Row};
use std::num::NonZeroU32;

/// Amounts are stored in hundredths of VND.
#[derive(Debug, PartialEq, Eq)]
pub struct Customer {
    pub id: i64,
    pub name: String,
    pub parent_name: Option<String>,
    pub company: bool,
    pub note: Option<String>,
    pub balance: i64,
    pub created_at: String,
    pub updated_at: String,
    pub trashed: bool,
}

pub struct SummaryFilter<'a> {
    pub query: &'a str,
    pub page: u32,
    pub size: NonZeroU32,
    pub sort: &'a str,
    pub filter_personal: bool,
    pub filter_company: bool,
}

pub struct Summary {
    pub total_unpaid: i64,
    pub customer_count: i64,
    pub customers: Vec<Customer>,
    pub page: u32,
    pub size: u32,
    pub total_pages: i64,
}

const FILTERED_CUSTOMERS: &str = "
    WITH balances AS (
        SELECT customer_id,
               SUM(CASE WHEN paid = 0 THEN amount ELSE 0 END) AS balance,
               MAX(debt_type = 'COMPANY') AS company
        FROM debts
        GROUP BY customer_id
    ),
    filtered AS (
        SELECT c.*, b.balance, b.company
        FROM customers c JOIN balances b ON b.customer_id = c.id
        WHERE c.trashed_at IS NULL AND b.balance > 0
          AND (c.name LIKE ?1 OR COALESCE(c.parent_name, '') LIKE ?1)
          AND ((NOT ?2 AND NOT ?3) OR (?2 AND NOT b.company) OR (?3 AND b.company))
    )";

pub fn get(db: &mut Connection, filter: SummaryFilter<'_>) -> Result<Summary> {
    let size = filter.size.get();
    let offset = i64::try_from(u64::from(filter.page) * u64::from(size))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let pattern = format!("%{}%", java_trim(filter.query));
    let sort = java_trim(filter.sort);
    let direction =
        if sort.eq_ignore_ascii_case("amountAsc") || sort.eq_ignore_ascii_case("dateAsc") {
            "ASC"
        } else {
            "DESC"
        };

    let tx = db.transaction()?;
    // The Java API's total is independent of the visible (possibly filtered) page.
    let total_unpaid = tx.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM debts WHERE paid = 0",
        [],
        |row| row.get(0),
    )?;
    let customer_count: i64 = tx.query_row(
        &format!("{FILTERED_CUSTOMERS} SELECT COUNT(*) FROM filtered"),
        params![pattern, filter.filter_personal, filter.filter_company],
        |row| row.get(0),
    )?;
    let customers = {
        let mut statement = tx.prepare(&format!(
            "{FILTERED_CUSTOMERS} SELECT * FROM filtered ORDER BY balance {direction}, id ASC
             LIMIT ?4 OFFSET ?5"
        ))?;
        let rows = statement.query_map(
            params![
                pattern,
                filter.filter_personal,
                filter.filter_company,
                size,
                offset
            ],
            read_customer,
        )?;
        rows.collect::<Result<Vec<_>>>()?
    };
    tx.commit()?;

    let size64 = i64::from(size);
    Ok(Summary {
        total_unpaid,
        customer_count,
        customers,
        page: filter.page,
        size,
        total_pages: customer_count / size64 + i64::from(customer_count % size64 != 0),
    })
}

fn java_trim(value: &str) -> &str {
    value.trim_matches(|ch| ch <= '\u{20}')
}

fn read_customer(row: &Row<'_>) -> Result<Customer> {
    Ok(Customer {
        id: row.get("id")?,
        name: row.get("name")?,
        parent_name: row.get("parent_name")?,
        company: row.get("company")?,
        note: row.get("note")?,
        balance: row.get("balance")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        trashed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, parent_name, trashed_at, created_at, updated_at)
             VALUES
               (1, 'An', 'Người nhà', NULL, '2026-11-27', '2026-11-27'),
               (2, 'Bình', NULL, NULL, '2026-11-27', '2026-11-27'),
               (3, 'Châu', NULL, '2026-11-27', '2026-11-27', '2026-11-27'),
               (4, 'Dũng', NULL, NULL, '2026-11-27', '2026-11-27'),
               (5, 'Em', NULL, NULL, '2026-11-27', '2026-11-27');
             INSERT INTO debts (customer_id, amount, debt_type, paid, occurred_at, created_at, updated_at)
             VALUES
               (1, 300000, 'PERSONAL', 0, '2026-11-27', '2026-11-27', '2026-11-27'),
               (1, 500000, 'COMPANY', 1, '2026-11-27', '2026-11-27', '2026-11-27'),
               (2, 100000, 'PERSONAL', 0, '2026-11-27', '2026-11-27', '2026-11-27'),
               (3, 700000, 'COMPANY', 0, '2026-11-27', '2026-11-27', '2026-11-27'),
               (4, 100000, 'PERSONAL', 0, '2026-11-27', '2026-11-27', '2026-11-27'),
               (5, 100000, 'PERSONAL', 1, '2026-11-27', '2026-11-27', '2026-11-27');",
        )
        .unwrap();
        db
    }

    fn filter() -> SummaryFilter<'static> {
        SummaryFilter {
            query: "",
            page: 0,
            size: 2.try_into().unwrap(),
            sort: "amountDesc",
            filter_personal: false,
            filter_company: false,
        }
    }

    #[test]
    fn summary_keeps_global_total_separate_from_filtered_customer_page() {
        let mut db = fixture();
        let all = get(&mut db, filter()).unwrap();
        assert_eq!(
            (all.total_unpaid, all.customer_count, all.total_pages),
            (1200000, 3, 2)
        );
        assert_eq!(
            all.customers
                .iter()
                .map(|customer| customer.id)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!((all.page, all.size), (0, 2));
        let company = get(
            &mut db,
            SummaryFilter {
                query: " Người nhà ",
                filter_company: true,
                ..filter()
            },
        )
        .unwrap();
        assert_eq!((company.total_unpaid, company.customer_count), (1200000, 1));
        let customer = &company.customers[0];
        assert_eq!(customer.balance, 300000);
        assert!(customer.company); // A paid company debt still determines customer kind.
        assert!(!customer.trashed);
    }

    #[test]
    fn personal_filter_and_ascending_order_keep_id_ties_and_empty_pages() {
        let mut db = fixture();
        let page = get(
            &mut db,
            SummaryFilter {
                filter_personal: true,
                sort: " DATEASC ",
                ..filter()
            },
        )
        .unwrap();
        assert_eq!(
            page.customers
                .iter()
                .map(|customer| customer.id)
                .collect::<Vec<_>>(),
            [2, 4]
        );
        let empty = get(
            &mut db,
            SummaryFilter {
                page: 2,
                ..filter()
            },
        )
        .unwrap();
        assert_eq!((empty.customer_count, empty.total_pages), (3, 2));
        assert!(empty.customers.is_empty());
    }
}
