use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
pub struct SaleItem {
    pub id: i64,
    pub product_id: Option<i64>,
    pub barcode: String,
    pub product_name: String,
    pub variant_name: Option<String>,
    pub qty: i32,
    pub unit_name: Option<String>,
    pub unit_factor: i32,
    pub product_unit_id: Option<i64>,
    pub unit_price: i64,
    pub cost_price: i64,
    pub line_total: i64,
}

/// Monetary fields use integer hundredths of VND.
#[derive(Debug, PartialEq, Eq)]
pub struct Sale {
    pub id: i64,
    pub code: String,
    pub customer_id: Option<i64>,
    pub customer_name: Option<String>,
    pub payment_method: String,
    pub total_amount: i64,
    pub discount_amount: i64,
    pub rounding_amount: i64,
    pub paid_amount: i64,
    pub debt_amount: i64,
    pub cost_total: i64,
    pub profit: i64,
    pub note: Option<String>,
    pub occurred_at: String,
    pub cancelled_at: Option<String>,
    pub debt_id: Option<i64>,
    pub items: Vec<SaleItem>,
    pub created_at: String,
    pub updated_at: String,
}

const HEADER_QUERY: &str = "
    SELECT s.*, c.name AS customer_name,
           s.total_amount - s.cost_total AS profit,
           (SELECT id FROM debts WHERE sale_id = s.id ORDER BY id LIMIT 1) AS debt_id
    FROM sales s
    LEFT JOIN customers c ON c.id = s.customer_id";

fn read_header(row: &Row<'_>) -> Result<Sale> {
    Ok(Sale {
        id: row.get("id")?,
        code: row.get("code")?,
        customer_id: row.get("customer_id")?,
        customer_name: row.get("customer_name")?,
        payment_method: row.get("payment_method")?,
        total_amount: row.get("total_amount")?,
        discount_amount: row.get("discount_amount")?,
        rounding_amount: row.get("rounding_amount")?,
        paid_amount: row.get("paid_amount")?,
        debt_amount: row.get("debt_amount")?,
        cost_total: row.get("cost_total")?,
        profit: row.get("profit")?,
        note: row.get("note")?,
        occurred_at: row.get("occurred_at")?,
        cancelled_at: row.get("cancelled_at")?,
        debt_id: row.get("debt_id")?,
        items: Vec::new(),
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn load_items(db: &Connection, sales: &mut [Sale]) -> Result<()> {
    if sales.is_empty() {
        return Ok(());
    }
    let mut by_id: BTreeMap<_, _> = sales.iter_mut().map(|sale| (sale.id, sale)).collect();
    // Bundled SQLite supports json_each. A single bound array avoids SQLite's
    // parameter count limit and keeps the list query to one item scan.
    let ids = by_id
        .keys()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut statement = db.prepare_cached(
        "SELECT sale_id, id, product_id, barcode, product_name, variant_name, qty, unit_name,
                unit_factor, product_unit_id, unit_price, cost_price, line_total
         FROM sale_items WHERE sale_id IN (SELECT value FROM json_each(?1))
         ORDER BY sale_id, id",
    )?;
    let mut rows = statement.query([format!("[{ids}]")])?;
    while let Some(row) = rows.next()? {
        let sale_id: i64 = row.get(0)?;
        let sale = by_id
            .get_mut(&sale_id)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        sale.items.push(SaleItem {
            id: row.get(1)?,
            product_id: row.get(2)?,
            barcode: row.get(3)?,
            product_name: row.get(4)?,
            variant_name: row.get(5)?,
            qty: row.get(6)?,
            unit_name: row.get(7)?,
            unit_factor: row.get::<_, i32>(8)?.max(1),
            product_unit_id: row.get(9)?,
            unit_price: row.get(10)?,
            cost_price: row.get(11)?,
            line_total: row.get(12)?,
        });
    }
    Ok(())
}

pub fn get(db: &mut Connection, id: i64) -> Result<Option<Sale>> {
    let tx = db.transaction()?;
    let sale = get_in_snapshot(&tx, id)?;
    tx.commit()?;
    Ok(sale)
}

/// Reads both header and items inside an existing transaction.
pub(crate) fn get_in_snapshot(db: &Connection, id: i64) -> Result<Option<Sale>> {
    let sql = format!("{HEADER_QUERY} WHERE s.id = ?1");
    let mut sale = db.query_row(&sql, [id], read_header).optional()?;
    if let Some(sale) = sale.as_mut() {
        load_items(db, std::slice::from_mut(sale))?;
    }
    Ok(sale)
}

pub struct SaleFilter<'a> {
    pub query: &'a str,
    pub from: Option<&'a str>,
    pub to_exclusive: Option<&'a str>,
    pub page: u32,
    pub size: std::num::NonZeroU32,
}

pub struct SalePage {
    pub content: Vec<Sale>,
    pub page: u32,
    pub size: u32,
    pub total_elements: i64,
    pub total_pages: i64,
}

/// Date bounds are normalized local date-times. The caller converts the UI's
/// inclusive last date into midnight of the following date.
pub fn search(db: &mut Connection, filter: SaleFilter<'_>) -> Result<SalePage> {
    const PREDICATE: &str = "
        WHERE (?1 IS NULL OR s.occurred_at >= ?1)
          AND (?2 IS NULL OR s.occurred_at < ?2)
          AND (s.code LIKE ?3 OR COALESCE(c.name, '') LIKE ?3)";
    let size = filter.size.get();
    let offset = i64::try_from(u64::from(filter.page) * u64::from(size))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let pattern = format!("%{}%", filter.query.trim());
    let tx = db.transaction()?;
    let total_elements: i64 = tx.query_row(
        &format!("SELECT COUNT(*) FROM sales s LEFT JOIN customers c ON c.id = s.customer_id {PREDICATE}"),
        params![filter.from, filter.to_exclusive, pattern],
        |row| row.get(0),
    )?;
    let mut content = {
        let mut statement = tx.prepare(&format!(
            "{HEADER_QUERY} {PREDICATE} ORDER BY s.occurred_at DESC, s.id DESC LIMIT ?4 OFFSET ?5"
        ))?;
        let rows = statement.query_map(
            params![filter.from, filter.to_exclusive, pattern, size, offset],
            read_header,
        )?;
        rows.collect::<Result<Vec<_>>>()?
    };
    load_items(&tx, &mut content)?;
    tx.commit()?;
    let size64 = i64::from(size);
    Ok(SalePage {
        content,
        page: filter.page,
        size,
        total_elements,
        total_pages: total_elements / size64 + i64::from(total_elements % size64 != 0),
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
            "INSERT INTO customers (id, name, created_at, updated_at)
             VALUES (2, 'Khách thử', '2026-11-27', '2026-11-27');
             INSERT INTO sales (id, code, payment_method, customer_id, total_amount, paid_amount,
                 debt_amount, rounding_amount, cost_total, occurred_at, created_at, updated_at, cancelled_at)
             VALUES
                (11, 'TEST-11', 'DEBT', 2, 1100000, 0, 1100000, 50000, 500000,
                 '2026-11-27T10:00:00', '2026-11-27', '2026-11-27', NULL),
                (12, 'TEST-12', 'CASH', 2, 100000, 100000, 0, 0, 0,
                 '2026-11-27T11:00:00', '2026-11-27', '2026-11-27', '2026-11-27T11:01:00'),
                (13, 'TEST-13', 'CASH', NULL, 100000, 100000, 0, 0, 0,
                 '2026-11-28T00:00:00', '2026-11-28', '2026-11-28', NULL);
             INSERT INTO debts (id, customer_id, sale_id, amount, occurred_at, created_at, updated_at)
             VALUES (8, 2, 11, 1100000, '2026-11-27', '2026-11-27', '2026-11-27');
             INSERT INTO sale_items (sale_id, barcode, product_name, variant_name, qty,
                 unit_name, unit_factor, unit_price, cost_price, line_total)
             VALUES (11, 'TEST-BC', 'Hàng đã xóa — Đỏ', 'Đỏ', 2,
                     'Gói', 0, 525000, 250000, 1050000);",
        )
        .unwrap();
        db
    }

    #[test]
    fn detail_preserves_historical_item_when_product_no_longer_exists() {
        let mut db = fixture();
        let sale = get(&mut db, 11).unwrap().unwrap();
        assert_eq!(sale.debt_id, Some(8));
        assert_eq!(sale.profit, 600000);
        assert_eq!(sale.rounding_amount, 50000);
        assert_eq!(sale.items.len(), 1);
        let line = &sale.items[0];
        assert_eq!(line.product_id, None);
        assert_eq!(line.product_name, "Hàng đã xóa — Đỏ");
        assert_eq!(line.variant_name.as_deref(), Some("Đỏ"));
        assert_eq!(line.unit_factor, 1);
        assert_eq!(line.line_total, 1050000);
        assert!(get(&mut db, 999).unwrap().is_none());
    }

    #[test]
    fn list_keeps_cancelled_sales_and_paginates_with_exclusive_end() {
        let mut db = fixture();
        let filter = SaleFilter {
            query: "  test-  ",
            from: Some("2026-11-27T00:00:00"),
            to_exclusive: Some("2026-11-28T00:00:00"),
            page: 0,
            size: 1.try_into().unwrap(),
        };
        let page = search(&mut db, filter).unwrap();
        assert_eq!((page.total_elements, page.total_pages), (2, 2));
        assert_eq!((page.page, page.size), (0, 1));
        assert_eq!(page.content[0].id, 12);
        assert!(page.content[0].cancelled_at.is_some());
        let second = search(
            &mut db,
            SaleFilter {
                query: "Khách",
                from: None,
                to_exclusive: None,
                page: 1,
                size: 1.try_into().unwrap(),
            },
        )
        .unwrap();
        assert_eq!(second.total_elements, 2);
        assert_eq!(second.content[0].id, 11);
        assert_eq!(second.content[0].items.len(), 1);
    }
}
