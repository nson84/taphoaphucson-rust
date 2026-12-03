use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use std::num::NonZeroU32;

/// Amounts use hundredths of a đồng inside SQLite.
#[derive(Debug, PartialEq, Eq)]
pub struct Debt {
    pub id: i64,
    pub customer_id: i64,
    pub customer_name: String,
    pub parent_name: Option<String>,
    pub debt_type: String,
    pub amount: i64,
    pub product_note: Option<String>,
    pub picker_name: Option<String>,
    pub occurred_at: String,
    pub paid: bool,
    pub paid_at: Option<String>,
    pub sale_id: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

pub struct DebtPage {
    pub content: Vec<Debt>,
    pub page: u32,
    pub size: u32,
    pub total_elements: i64,
    pub total_pages: i64,
}

#[derive(Default)]
pub struct DateFilter {
    pub year: Option<i32>,
    pub month: Option<i32>,
    pub day: Option<i32>,
}

pub enum PaymentFilter<'a> {
    All,
    Unpaid,
    /// The caller supplies the retention cutoff in local shop time.
    RecentlyPaid {
        paid_since: &'a str,
    },
}

pub struct DebtFilter<'a> {
    pub date: DateFilter,
    pub payment: PaymentFilter<'a>,
    pub page: u32,
    pub size: NonZeroU32,
    pub sort: &'a str,
}

#[derive(Debug)]
pub enum ListError {
    CustomerNotFound,
    DateFilter(&'static str),
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for ListError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl std::fmt::Display for ListError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::CustomerNotFound => "Không tìm thấy khách hàng",
            Self::DateFilter(message) => message,
            Self::Database(_) => "Không thể đọc sổ nợ",
        })
    }
}

impl std::error::Error for ListError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

const SELECT_DEBT: &str = "
    SELECT d.*, c.name AS customer_name, c.parent_name
    FROM debts d JOIN customers c ON c.id = d.customer_id";

pub fn get(db: &Connection, id: i64) -> Result<Option<Debt>> {
    db.query_row(&format!("{SELECT_DEBT} WHERE d.id = ?1"), [id], read_debt)
        .optional()
}

pub(crate) fn search_unpaid(
    db: &mut Connection,
    query: &str,
    debt_type: Option<&str>,
    page: u32,
    size: NonZeroU32,
    sort: &str,
) -> Result<DebtPage> {
    const FILTER: &str = "
        WHERE d.paid = 0 AND (?2 IS NULL OR d.debt_type = ?2)
        AND (?1 = '' OR c.name LIKE '%' || ?1 || '%'
            OR COALESCE(d.picker_name, '') LIKE '%' || ?1 || '%'
            OR COALESCE(d.product_note, '') LIKE '%' || ?1 || '%')";
    let tx = db.transaction()?;
    let query = query.trim();
    let size = size.get();
    let offset = i64::try_from(u64::from(page) * u64::from(size))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let total_elements: i64 = tx.query_row(
        &format!("SELECT COUNT(*) FROM debts d JOIN customers c ON c.id = d.customer_id {FILTER}"),
        params![query, debt_type],
        |row| row.get(0),
    )?;
    let content = {
        let order = debt_order(sort);
        let mut statement = tx.prepare(&format!(
            "{SELECT_DEBT} {FILTER} ORDER BY {order} LIMIT ?3 OFFSET ?4"
        ))?;
        let rows = statement.query_map(params![query, debt_type, size, offset], read_debt)?;
        rows.collect::<Result<Vec<_>>>()?
    };
    tx.commit()?;
    Ok(DebtPage {
        content,
        page,
        size,
        total_elements,
        total_pages: total_elements.div_euclid(i64::from(size))
            + i64::from(total_elements % i64::from(size) != 0),
    })
}

/// `current_year` is derived from Vietnam local time by the caller.
pub fn list_by_customer(
    db: &mut Connection,
    customer_id: i64,
    filter: DebtFilter<'_>,
    current_year: i32,
) -> std::result::Result<DebtPage, ListError> {
    const PREDICATE: &str = "
        WHERE d.customer_id = ?1
          AND (?2 IS NULL OR d.occurred_at >= ?2)
          AND (?3 IS NULL OR d.occurred_at < ?3)
          AND (?4 IS NULL OR d.paid = ?4)
          AND (?5 IS NULL OR d.paid_at >= ?5)";

    let tx = db.transaction()?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM customers WHERE id = ?1)",
        [customer_id],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(ListError::CustomerNotFound);
    }
    let (from, to) = match date_range(filter.date, current_year).map_err(ListError::DateFilter)? {
        Some((from, to)) => (Some(from), Some(to)),
        None => (None, None),
    };
    let (paid, paid_since) = match filter.payment {
        PaymentFilter::All => (None, None),
        PaymentFilter::Unpaid => (Some(false), None),
        PaymentFilter::RecentlyPaid { paid_since } => (Some(true), Some(paid_since)),
    };
    let size = filter.size.get();
    let offset = i64::try_from(u64::from(filter.page) * u64::from(size))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let order = debt_order(filter.sort);
    let total_elements: i64 = tx.query_row(
        &format!("SELECT COUNT(*) FROM debts d {PREDICATE}"),
        params![customer_id, from, to, paid, paid_since],
        |row| row.get(0),
    )?;
    let content = {
        let mut statement = tx.prepare(&format!(
            "{SELECT_DEBT} {PREDICATE} ORDER BY d.paid ASC, {order} LIMIT ?6 OFFSET ?7"
        ))?;
        let rows = statement.query_map(
            params![customer_id, from, to, paid, paid_since, size, offset],
            read_debt,
        )?;
        rows.collect::<Result<Vec<_>>>()?
    };
    tx.commit()?;
    let size64 = i64::from(size);
    Ok(DebtPage {
        content,
        page: filter.page,
        size,
        total_elements,
        total_pages: total_elements / size64 + i64::from(total_elements % size64 != 0),
    })
}

fn debt_order(sort: &str) -> &'static str {
    let sort = sort.trim_matches(|ch| ch <= '\u{20}');
    if sort.eq_ignore_ascii_case("amountAsc") {
        "d.amount ASC, d.id ASC"
    } else if sort.eq_ignore_ascii_case("amountDesc") {
        "d.amount DESC, d.id DESC"
    } else if sort.eq_ignore_ascii_case("dateAsc") {
        "d.occurred_at ASC, d.id ASC"
    } else {
        "d.occurred_at DESC, d.id DESC"
    }
}

fn date_range(
    filter: DateFilter,
    current_year: i32,
) -> std::result::Result<Option<(String, String)>, &'static str> {
    let DateFilter { year, month, day } = filter;
    if year.is_some_and(|year| !(2000..=current_year.saturating_add(1)).contains(&year)) {
        return Err("Năm không hợp lệ");
    }
    if month.is_some_and(|month| !(1..=12).contains(&month)) {
        return Err("Tháng phải từ 1 đến 12");
    }
    if day.is_some_and(|day| !(1..=31).contains(&day)) {
        return Err("Ngày phải từ 1 đến 31");
    }
    if day.is_some() && (year.is_none() || month.is_none()) {
        return Err("Lọc theo ngày cần đủ năm và tháng");
    }
    let Some(year) = year else {
        return if month.is_some() {
            Err("Lọc theo tháng cần có năm")
        } else {
            Ok(None)
        };
    };
    let next_year = || year.checked_add(1).ok_or("Năm không hợp lệ");
    let bounds = match month {
        Some(month) => {
            let start_day = day.unwrap_or(1);
            let days = days_in_month(year, month);
            if start_day > days {
                return Err("Ngày không tồn tại");
            }
            let end = if day.is_some() && start_day < days {
                (year, month, start_day + 1)
            } else if month < 12 {
                (year, month + 1, 1)
            } else {
                (next_year()?, 1, 1)
            };
            ((year, month, start_day), end)
        }
        None => ((year, 1, 1), (next_year()?, 1, 1)),
    };
    let timestamp = |(year, month, day)| format!("{year:04}-{month:02}-{day:02}T00:00:00");
    Ok(Some((timestamp(bounds.0), timestamp(bounds.1))))
}

fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn read_debt(row: &Row<'_>) -> Result<Debt> {
    Ok(Debt {
        id: row.get("id")?,
        customer_id: row.get("customer_id")?,
        customer_name: row.get("customer_name")?,
        parent_name: row.get("parent_name")?,
        debt_type: row
            .get::<_, Option<String>>("debt_type")?
            .unwrap_or_else(|| "PERSONAL".into()),
        amount: row.get("amount")?,
        product_note: row.get("product_note")?,
        picker_name: row.get("picker_name")?,
        occurred_at: row.get("occurred_at")?,
        paid: row.get("paid")?,
        paid_at: row.get("paid_at")?,
        sale_id: row.get("sale_id")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, parent_name, created_at, updated_at)
             VALUES (1, 'Khách thử', 'Xưởng thử', '2026-11-27', '2026-11-27');
             INSERT INTO debts
                (id, customer_id, debt_type, amount, product_note, picker_name, occurred_at, paid,
                 paid_at, created_at, updated_at)
             VALUES
                (1, 1, 'COMPANY', 100000, 'Hàng thử', 'Người lấy', '2026-11-26T10:00:00', 0,
                 NULL, '2026-11-26', '2026-11-26'),
                (2, 1, 'PERSONAL', 100000, NULL, NULL, '2026-11-27T10:00:00', 0,
                 NULL, '2026-11-27', '2026-11-27'),
                (3, 1, 'PERSONAL', 500000, NULL, NULL, '2026-11-27T11:00:00', 1,
                 '2026-11-27T13:00:00', '2026-11-27', '2026-11-27'),
                (4, 1, 'PERSONAL', 600000, NULL, NULL, '2026-09-01T11:00:00', 1,
                 '2026-09-01T13:00:00', '2026-09-01', '2026-09-01');",
        )
        .unwrap();
        db
    }

    fn filter() -> DebtFilter<'static> {
        DebtFilter {
            date: DateFilter::default(),
            payment: PaymentFilter::All,
            page: 0,
            size: 20.try_into().unwrap(),
            sort: "dateDesc",
        }
    }

    #[test]
    fn global_search_filters_unpaid_type_and_picker_with_stable_pages() {
        let mut db = fixture();
        let size = NonZeroU32::new(1).unwrap();
        let first = search_unpaid(&mut db, "", None, 0, size, "amountDesc").unwrap();
        assert_eq!(first.total_elements, 2);
        assert_eq!(first.total_pages, 2);
        assert_eq!(first.content[0].id, 2);
        let second = search_unpaid(&mut db, "", None, 1, size, "amountDesc").unwrap();
        assert_eq!(second.content[0].id, 1);
        let company = search_unpaid(&mut db, "  Người  ", Some("COMPANY"), 0, size, "").unwrap();
        assert_eq!(company.content[0].id, 1);
        assert!(
            search_unpaid(&mut db, "Hàng", Some("PERSONAL"), 0, size, "")
                .unwrap()
                .content
                .is_empty()
        );
    }

    #[test]
    fn debt_detail_maps_related_name_and_nullable_sale() {
        let db = fixture();
        let debt = get(&db, 1).unwrap().unwrap();
        assert_eq!(debt.customer_name, "Khách thử");
        assert_eq!(debt.parent_name.as_deref(), Some("Xưởng thử"));
        assert_eq!(debt.debt_type, "COMPANY");
        assert_eq!(debt.product_note.as_deref(), Some("Hàng thử"));
        assert_eq!(debt.picker_name.as_deref(), Some("Người lấy"));
        assert_eq!(debt.sale_id, None);
        assert!(get(&db, 99).unwrap().is_none());
    }

    #[test]
    fn lists_unpaid_before_paid_and_filters_paid_retention_independently_of_debt_date() {
        let mut db = fixture();
        let all = list_by_customer(&mut db, 1, filter(), 2026).unwrap();
        assert_eq!(
            all.content.iter().map(|debt| debt.id).collect::<Vec<_>>(),
            [2, 1, 3, 4]
        );
        let recent = list_by_customer(
            &mut db,
            1,
            DebtFilter {
                payment: PaymentFilter::RecentlyPaid {
                    paid_since: "2026-09-28T12:00:00",
                },
                ..filter()
            },
            2026,
        )
        .unwrap();
        assert_eq!(recent.content[0].id, 3);
        assert_eq!(
            (
                recent.page,
                recent.size,
                recent.total_elements,
                recent.total_pages
            ),
            (0, 20, 1, 1)
        );
        let unpaid = list_by_customer(
            &mut db,
            1,
            DebtFilter {
                payment: PaymentFilter::Unpaid,
                sort: "amountAsc",
                date: DateFilter {
                    year: Some(2026),
                    month: Some(11),
                    day: None,
                },
                page: 1,
                size: 1.try_into().unwrap(),
            },
            2026,
        )
        .unwrap();
        assert_eq!(unpaid.content[0].id, 2);
        assert_eq!((unpaid.total_elements, unpaid.total_pages), (2, 2));
        assert!(matches!(
            list_by_customer(&mut db, 99, filter(), 2026),
            Err(ListError::CustomerNotFound)
        ));
    }

    #[test]
    fn validates_gregorian_dates_and_uses_exclusive_midnight_end() {
        assert_eq!(
            date_range(
                DateFilter {
                    year: Some(2024),
                    month: Some(2),
                    day: Some(29)
                },
                2026
            )
            .unwrap(),
            Some(("2024-02-29T00:00:00".into(), "2024-03-01T00:00:00".into())),
        );
        assert_eq!(
            date_range(
                DateFilter {
                    year: Some(2026),
                    month: Some(2),
                    day: Some(29)
                },
                2026
            ),
            Err("Ngày không tồn tại"),
        );
        assert!(date_range(
            DateFilter {
                month: Some(11),
                ..DateFilter::default()
            },
            2026
        )
        .is_err());
        let mut db = fixture();
        let day = list_by_customer(
            &mut db,
            1,
            DebtFilter {
                date: DateFilter {
                    year: Some(2026),
                    month: Some(11),
                    day: Some(26),
                },
                ..filter()
            },
            2026,
        )
        .unwrap();
        assert_eq!(
            day.content.iter().map(|debt| debt.id).collect::<Vec<_>>(),
            [1]
        );
    }
}
