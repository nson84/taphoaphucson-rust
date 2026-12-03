use phuc_son_domain::stock::restored_stock;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};

#[derive(Debug)]
pub(crate) enum Error {
    Database(rusqlite::Error),
    MissingSale,
    AlreadyCancelled,
    DebtPaid,
    DebtPartlyPaid,
    MultipleLinkedDebts,
    StockOverflow,
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(error) => write!(formatter, "{error}"),
            Self::MissingSale => formatter.write_str("Không tìm thấy hóa đơn"),
            Self::AlreadyCancelled => formatter.write_str("Hóa đơn đã hủy"),
            Self::DebtPaid => formatter.write_str("Không thể hủy hóa đơn: khoản nợ đã trả"),
            Self::DebtPartlyPaid => {
                formatter.write_str("Không thể hủy hóa đơn: khoản nợ đã được trả một phần")
            }
            Self::MultipleLinkedDebts => formatter.write_str("Hóa đơn có nhiều khoản nợ liên kết"),
            Self::StockOverflow => formatter.write_str("Tồn kho vượt giới hạn khi hoàn hàng"),
        }
    }
}

pub(crate) fn cancel(db: &mut Connection, id: i64, cancelled_at: &str) -> Result<(), Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    cancel_in_transaction(&tx, id, cancelled_at)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn cancel_in_transaction(
    tx: &Transaction<'_>,
    id: i64,
    cancelled_at: &str,
) -> Result<(), Error> {
    let (expected_debt, is_cancelled): (i64, bool) = tx
        .query_row(
            "SELECT debt_amount, cancelled_at IS NOT NULL FROM sales WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(Error::MissingSale)?;
    if is_cancelled {
        return Err(Error::AlreadyCancelled);
    }

    let mut statement =
        tx.prepare("SELECT id, customer_id, amount, paid FROM debts WHERE sale_id = ?1 LIMIT 2")?;
    let mut debts = statement.query([id])?;
    if let Some(debt) = debts.next()? {
        let (debt_id, customer_id, amount, paid): (i64, i64, i64, bool) =
            (debt.get(0)?, debt.get(1)?, debt.get(2)?, debt.get(3)?);
        if debts.next()?.is_some() {
            return Err(Error::MultipleLinkedDebts);
        }
        if paid {
            return Err(Error::DebtPaid);
        }
        if amount != expected_debt {
            return Err(Error::DebtPartlyPaid);
        }
        tx.execute("DELETE FROM debts WHERE id = ?1", [debt_id])?;
        crate::trash::sync_customer_trash(tx, customer_id, cancelled_at)?;
    }

    let mut statement = tx.prepare(
        "SELECT product_id, qty, unit_factor, stock_deducted
         FROM sale_items WHERE sale_id = ?1 AND product_id IS NOT NULL ORDER BY id",
    )?;
    let items = statement.query_map([id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i32>(1)?,
            row.get::<_, i32>(2)?,
            row.get::<_, Option<i32>>(3)?,
        ))
    })?;
    for item in items {
        let (product_id, quantity, factor, deducted) = item?;
        let current = tx.query_row(
            "SELECT stock_qty FROM products WHERE id = ?1",
            [product_id],
            |row| row.get(0),
        )?;
        let restored =
            restored_stock(current, quantity, factor, deducted).ok_or(Error::StockOverflow)?;
        tx.execute(
            "UPDATE products SET stock_qty = ?1, updated_at = ?2 WHERE id = ?3",
            params![restored, cancelled_at, product_id],
        )?;
    }
    tx.execute(
        "UPDATE sales SET cancelled_at = ?1, updated_at = ?1 WHERE id = ?2",
        params![cancelled_at, id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-01-01T11:00:00";

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute_batch(include_str!("../migrations/001_sales_core.sql"))
            .unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, created_at, updated_at)
                 VALUES (1, 'Khách thử', '2026-01-01', '2026-01-01');
             INSERT INTO products (id, barcode, name, sell_price, cost_price, stock_qty, created_at, updated_at)
                 VALUES (1, 'P01', 'Hàng thử', 100000, 50000, 0, '2026-01-01', '2026-01-01');
             INSERT INTO sales (id, code, customer_id, payment_method, total_amount, paid_amount,
                 debt_amount, occurred_at, created_at, updated_at)
                 VALUES (1, 'HD01', 1, 'DEBT', 200000, 0, 200000, '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO sale_items (sale_id, product_id, barcode, product_name, qty, unit_price,
                 cost_price, line_total, unit_factor, stock_deducted)
                 VALUES (1, 1, 'P01', 'Hàng thử', 2, 100000, 50000, 200000, 3, 1),
                        (1, 1, 'P01', 'Hàng thử', 2, 100000, 50000, 200000, 3, NULL);
             INSERT INTO debts (id, sale_id, customer_id, amount, occurred_at, created_at, updated_at)
                 VALUES (1, 1, 1, 200000, '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO debts (id, customer_id, amount, paid, occurred_at, created_at, updated_at)
                 VALUES (2, 1, 200000, 1, '2026-01-01', '2026-01-01', '2026-01-01');",
        )
        .unwrap();
        db
    }

    fn scalar(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn restores_snapshots_and_legacy_fallback_once() {
        let mut db = fixture();
        cancel(&mut db, 1, NOW).unwrap();
        assert!(matches!(
            cancel(&mut db, 1, NOW),
            Err(Error::AlreadyCancelled)
        ));
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 7);
        assert_eq!(
            scalar(&db, "SELECT count(*) FROM debts WHERE sale_id = 1"),
            0
        );
        assert_eq!(
            scalar(&db, "SELECT trashed_at IS NOT NULL FROM customers"),
            1
        );
        assert_eq!(scalar(&db, "SELECT cancelled_at IS NOT NULL FROM sales"), 1);
    }

    #[test]
    fn blocks_paid_and_partly_paid_debt() {
        let mut db = fixture();
        db.execute("UPDATE debts SET paid = 1 WHERE id = 1", [])
            .unwrap();
        assert!(matches!(cancel(&mut db, 1, NOW), Err(Error::DebtPaid)));
        db.execute(
            "UPDATE debts SET paid = 0, amount = 100000 WHERE id = 1",
            [],
        )
        .unwrap();
        assert!(matches!(
            cancel(&mut db, 1, NOW),
            Err(Error::DebtPartlyPaid)
        ));
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 0);
        assert_eq!(
            scalar(&db, "SELECT count(*) FROM debts WHERE sale_id = 1"),
            1
        );
        assert_eq!(scalar(&db, "SELECT cancelled_at IS NULL FROM sales"), 1);
    }

    #[test]
    fn stock_overflow_rolls_back_debt_removal_and_prior_stock_change() {
        let mut db = fixture();
        db.execute("UPDATE products SET stock_qty = 2147483646", [])
            .unwrap();
        assert!(matches!(cancel(&mut db, 1, NOW), Err(Error::StockOverflow)));
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 2147483646);
        assert_eq!(
            scalar(&db, "SELECT count(*) FROM debts WHERE sale_id = 1"),
            1
        );
        assert_eq!(scalar(&db, "SELECT trashed_at IS NULL FROM customers"), 1);
        assert_eq!(scalar(&db, "SELECT cancelled_at IS NULL FROM sales"), 1);
    }
}
