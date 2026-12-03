use crate::summary_read::Customer;
use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use std::num::NonZeroU32;

pub enum CustomerView<'a> {
    Standard,
    /// Callers compute the retention cutoff using local shop time.
    Trash {
        paid_since: &'a str,
    },
}

pub fn get(db: &Connection, id: i64, view: CustomerView<'_>) -> Result<Option<Customer>> {
    let paid_since = match view {
        CustomerView::Standard => None,
        CustomerView::Trash { paid_since } => Some(paid_since),
    };
    db.query_row(
        "SELECT c.*, EXISTS(
             SELECT 1 FROM debts WHERE customer_id = c.id AND debt_type = 'COMPANY'
         ) AS company, COALESCE((
             SELECT SUM(amount) FROM debts
             WHERE customer_id = c.id AND CASE
                 WHEN ?2 IS NOT NULL THEN paid = 1 AND paid_at >= ?2
                 WHEN c.trashed_at IS NOT NULL THEN paid = 1
                 ELSE paid = 0
             END
         ), 0) AS balance
         FROM customers c WHERE c.id = ?1",
        params![id, paid_since],
        read_customer,
    )
    .optional()
}

pub struct CustomerFilter<'a> {
    pub query: &'a str,
    pub page: u32,
    pub size: NonZeroU32,
    pub sort: &'a str,
    pub name_only: bool,
    pub filter_personal: bool,
    pub filter_company: bool,
    pub suggest: bool,
}

pub struct CustomerPage {
    pub content: Vec<Customer>,
    pub page: u32,
    pub size: u32,
    pub total_elements: i64,
    pub total_pages: i64,
}

const FILTERED_CUSTOMERS: &str = "
    WITH balances AS (
        SELECT customer_id,
               SUM(CASE WHEN paid = 0 THEN amount ELSE 0 END) AS balance,
               MAX(debt_type = 'COMPANY') AS company
        FROM debts GROUP BY customer_id
    ), filtered AS (
        SELECT c.*, COALESCE(b.balance, 0) AS balance, COALESCE(b.company, 0) AS company
        FROM customers c LEFT JOIN balances b ON b.customer_id = c.id
        WHERE (?5 OR (c.trashed_at IS NULL AND b.balance > 0))
          AND (c.name LIKE ?1 OR ((?5 OR NOT ?2) AND COALESCE(c.parent_name, '') LIKE ?1))
          AND ((NOT ?3 AND NOT ?4) OR (?3 AND NOT COALESCE(b.company, 0))
               OR (?4 AND COALESCE(b.company, 0)))
    )";

pub fn search(db: &mut Connection, filter: CustomerFilter<'_>) -> Result<CustomerPage> {
    let query = java_trim(filter.query);
    let sort = java_trim(filter.sort);
    let pattern = format!("%{query}%");
    let size = filter.size.get();
    let offset = i64::try_from(u64::from(filter.page) * u64::from(size))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;

    let order = if filter.suggest {
        "CASE WHEN balance > 0 THEN 0 ELSE 1 END,
         CASE WHEN name = ?8 COLLATE NOCASE THEN 0
              WHEN name LIKE ?8 || '%' THEN 1
              WHEN COALESCE(parent_name, '') LIKE ?1 THEN 2 ELSE 3 END,
         name COLLATE NOCASE ASC, id ASC"
    } else if sort.eq_ignore_ascii_case("amountAsc") || sort.eq_ignore_ascii_case("dateAsc") {
        "balance ASC, id ASC"
    } else {
        "balance DESC, id ASC"
    };
    let tx = db.transaction()?;
    let total_elements: i64 = tx.query_row(
        &format!("{FILTERED_CUSTOMERS} SELECT COUNT(*) FROM filtered"),
        params![
            pattern,
            filter.name_only,
            filter.filter_personal,
            filter.filter_company,
            filter.suggest
        ],
        |row| row.get(0),
    )?;
    let content = {
        let mut statement = tx.prepare(&format!(
            "{FILTERED_CUSTOMERS} SELECT * FROM filtered ORDER BY {order} LIMIT ?6 OFFSET ?7"
        ))?;
        let base = params![
            pattern,
            filter.name_only,
            filter.filter_personal,
            filter.filter_company,
            filter.suggest,
            size,
            offset
        ];
        if filter.suggest {
            let mut bindings = base.to_vec();
            bindings.push(&query);
            statement
                .query_map(bindings.as_slice(), read_customer)?
                .collect::<Result<Vec<_>>>()?
        } else {
            statement
                .query_map(base, read_customer)?
                .collect::<Result<Vec<_>>>()?
        }
    };
    tx.commit()?;
    let size64 = i64::from(size);
    Ok(CustomerPage {
        content,
        page: filter.page,
        size,
        total_elements,
        total_pages: total_elements / size64 + i64::from(total_elements % size64 != 0),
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
        trashed: row.get::<_, Option<String>>("trashed_at")?.is_some(),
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
                (1, 'Minh', NULL, '2026-11-27', '2026-11-27', '2026-11-27'),
                (2, 'Minh Anh', NULL, NULL, '2026-11-27', '2026-11-27'),
                (3, 'Lan', 'Minh', NULL, '2026-11-27', '2026-11-27');
             INSERT INTO debts (customer_id, amount, debt_type, paid, paid_at,
                                occurred_at, created_at, updated_at)
             VALUES
                (1, 200000, 'COMPANY', 1, '2026-09-01T10:00:00', '2026-09-01', '2026-09-01', '2026-09-01'),
                (1, 300000, 'PERSONAL', 1, '2026-11-27T10:00:00', '2026-11-27', '2026-11-27', '2026-11-27'),
                (2, 100000, 'PERSONAL', 0, NULL, '2026-11-27', '2026-11-27', '2026-11-27'),
                (2, 400000, 'PERSONAL', 1, '2026-11-27T11:00:00', '2026-11-27', '2026-11-27', '2026-11-27');",
        ).unwrap();
        db
    }

    fn filter() -> CustomerFilter<'static> {
        CustomerFilter {
            query: "Minh",
            page: 0,
            size: 20.try_into().unwrap(),
            sort: "amountDesc",
            name_only: true,
            filter_personal: false,
            filter_company: false,
            suggest: false,
        }
    }

    #[test]
    fn shows_different_balances_for_regular_and_trash_detail() {
        let db = fixture();
        let trashed = get(&db, 1, CustomerView::Standard).unwrap().unwrap();
        assert!(trashed.trashed && trashed.company);
        assert_eq!(trashed.balance, 500000);
        let closed_recent = CustomerView::Trash {
            paid_since: "2026-09-28T12:00:00",
        };
        assert_eq!(get(&db, 1, closed_recent).unwrap().unwrap().balance, 300000);
        let active = get(&db, 2, CustomerView::Standard).unwrap().unwrap();
        assert!(!active.trashed);
        assert_eq!(active.balance, 100000);
        let active_recent = CustomerView::Trash {
            paid_since: "2026-09-28T12:00:00",
        };
        assert_eq!(get(&db, 2, active_recent).unwrap().unwrap().balance, 400000);
        assert!(get(&db, 4, CustomerView::Standard).unwrap().is_none());
    }

    #[test]
    fn suggestions_include_zero_balance_and_order_active_debt_before_exact_match() {
        let mut db = fixture();
        let list = search(&mut db, filter()).unwrap();
        assert_eq!(
            (list.page, list.size, list.total_elements, list.total_pages),
            (0, 20, 1, 1)
        );
        assert_eq!(list.content[0].id, 2);
        let all = search(
            &mut db,
            CustomerFilter {
                suggest: true,
                ..filter()
            },
        )
        .unwrap();
        let ids: Vec<_> = all.content.iter().map(|customer| customer.id).collect();
        assert_eq!(ids, [2, 1, 3]); // Parent-name hits still match in suggest mode.
        assert!(all.content[1].trashed);
        assert_eq!(all.content[1].balance, 0);
        let company = search(
            &mut db,
            CustomerFilter {
                suggest: true,
                filter_company: true,
                ..filter()
            },
        )
        .unwrap();
        assert_eq!(company.total_elements, 1);
        assert_eq!(company.content[0].id, 1);
    }
}
