use crate::debt_create::{self, DebtType};
use phuc_son_domain::{
    payment::{settle, SettlementError},
    stock, PaymentMethod,
};
use rusqlite::{params, OptionalExtension, Transaction};
#[cfg(test)]
use rusqlite::{Connection, TransactionBehavior};

pub(crate) struct Line {
    pub product_id: i64,
    pub unit_id: Option<i64>,
    pub variant_id: Option<i64>,
    pub quantity: i32,
    pub price: Option<i64>,
}

/// Inputs already normalized by the caller. Time uses the store's local calendar.
pub(crate) struct Request<'a> {
    pub request_id: &'a str,
    pub code: &'a str,
    pub customer_id: Option<i64>,
    pub method: PaymentMethod,
    pub discount: i64,
    pub tendered: i64,
    pub occurred_at: &'a str,
    pub recorded_at: &'a str,
    pub note: Option<&'a str>,
    pub lines: &'a [Line],
}

pub(crate) struct NamedCustomer<'a> {
    pub name: &'a str,
    pub parent_name: Option<&'a str>,
    pub picker_name: Option<&'a str>,
    pub product_note: Option<&'a str>,
    pub debt_type: DebtType,
}

#[derive(Debug)]
pub(crate) enum Error {
    Database(rusqlite::Error),
    InvalidLine,
    EmptyCart,
    MissingProduct,
    StaleUnit,
    StaleVariant,
    InvalidCustomer,
    AmountOverflow,
    Payment(SettlementError),
}

impl From<rusqlite::Error> for Error {
    fn from(value: rusqlite::Error) -> Self {
        Self::Database(value)
    }
}

fn method_name(method: PaymentMethod) -> &'static str {
    match method {
        PaymentMethod::Cash => "CASH",
        PaymentMethod::Transfer => "TRANSFER",
        PaymentMethod::Card => "CARD",
        PaymentMethod::Wallet => "WALLET",
        PaymentMethod::Debt => "DEBT",
        PaymentMethod::Mixed => "MIXED",
    }
}

#[cfg(test)]
pub(crate) fn checkout(db: &mut Connection, request: Request<'_>) -> Result<i64, Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let sale_id = checkout_in_transaction(&tx, request, None)?;
    tx.commit()?;
    Ok(sale_id)
}

pub(crate) fn sale_for_request(
    tx: &Transaction<'_>,
    request_id: &str,
) -> rusqlite::Result<Option<i64>> {
    let id = request_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    tx.query_row(
        "SELECT id FROM sales WHERE client_request_id = ?1",
        [id],
        |row| row.get(0),
    )
    .optional()
}

pub(crate) fn checkout_in_transaction(
    tx: &Transaction<'_>,
    request: Request<'_>,
    named_customer: Option<NamedCustomer<'_>>,
) -> Result<i64, Error> {
    if request.lines.is_empty() {
        return Err(Error::EmptyCart);
    }
    let request_id = Some(request.request_id.trim()).filter(|id| !id.is_empty());
    if let Some(id) = sale_for_request(tx, request.request_id)? {
        return Ok(id);
    }
    let normalized_name = named_customer
        .as_ref()
        .map(|customer| debt_create::normalize(customer.name));
    let has_customer = match (normalized_name.as_ref(), request.customer_id) {
        (Some(name), _) => !name.is_empty(),
        (None, Some(id)) => {
            let name: String = tx
                .query_row("SELECT name FROM customers WHERE id = ?1", [id], |row| {
                    row.get(0)
                })
                .optional()?
                .ok_or(Error::InvalidCustomer)?;
            !name.trim().is_empty()
        }
        (None, None) => false,
    };
    tx.execute(
        "INSERT INTO sales (code, client_request_id, customer_id, payment_method,
         total_amount, discount_amount, paid_amount, occurred_at, created_at, updated_at, note)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, 0, ?6, ?7, ?7, ?8)",
        params![
            request.code,
            request_id,
            request.customer_id,
            method_name(request.method),
            request.discount,
            request.occurred_at,
            request.recorded_at,
            request.note
        ],
    )?;
    let sale_id = tx.last_insert_rowid();
    let mut merchandise = 0i64;
    let mut cost_total = 0i64;
    let mut debt_lines = Vec::new();
    for line in request.lines {
        let (barcode, name, base_unit, base_price, base_cost, available): (
            String,
            String,
            Option<String>,
            i64,
            i64,
            i32,
        ) = tx
            .query_row(
                "SELECT barcode, name, unit, sell_price, cost_price, stock_qty
                 FROM products WHERE active = 1 AND id = ?1",
                [line.product_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Error::MissingProduct)?;
        let unit = tx
            .query_row(
                "SELECT id, name, factor, sell_price, cost_price, is_base
             FROM product_units WHERE product_id = ?1 AND (?2 IS NULL OR id = ?2)
             ORDER BY is_base DESC, sort_order, id LIMIT 1",
                params![line.product_id, line.unit_id],
                |row| {
                    Ok((
                        Some(row.get::<_, i64>(0)?),
                        row.get::<_, String>(1)?,
                        row.get::<_, i32>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, bool>(5)?,
                    ))
                },
            )
            .optional()?;
        let (unit_id, unit_name, factor, mut price, mut cost, is_base) = match unit {
            Some(unit) => unit,
            None if line.unit_id.is_none() => (
                None,
                base_unit.unwrap_or_else(|| "Cái".into()),
                1,
                base_price,
                base_cost,
                true,
            ),
            None => return Err(Error::StaleUnit),
        };
        let variant = if let Some(id) = line.variant_id {
            let (name, variant_price, variant_cost): (String, Option<i64>, Option<i64>) = tx.query_row(
                "SELECT name, sell_price, cost_price FROM product_variants WHERE id = ?1 AND product_id = ?2",
                params![id, line.product_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?.ok_or(Error::StaleVariant)?;
            if is_base {
                price = variant_price.unwrap_or(price);
                cost = variant_cost.unwrap_or(cost);
            }
            Some(name)
        } else {
            None
        };
        let price = line.price.unwrap_or(price);
        if price < 0 || price % 50_000 != 0 {
            return Err(Error::InvalidLine);
        }
        let deducted =
            stock::deducted(available, line.quantity, factor).ok_or(Error::InvalidLine)?;
        let line_total = price
            .checked_mul(i64::from(line.quantity))
            .ok_or(Error::AmountOverflow)?;
        let line_cost = cost
            .checked_mul(i64::from(line.quantity))
            .ok_or(Error::AmountOverflow)?;
        merchandise = merchandise
            .checked_add(line_total)
            .ok_or(Error::AmountOverflow)?;
        cost_total = cost_total
            .checked_add(line_cost)
            .ok_or(Error::AmountOverflow)?;
        if named_customer
            .as_ref()
            .is_some_and(|customer| customer.product_note.and_then(trim_note).is_none())
        {
            debt_lines.push(format!("-{name} x{}", line.quantity));
        }
        let snapshot_name = match &variant {
            Some(variant) if !variant.trim().is_empty() => format!("{name} — {variant}"),
            _ => name,
        };
        tx.execute(
            "INSERT INTO sale_items (sale_id, product_id, barcode, product_name, variant_name, qty,
             unit_price, cost_price, line_total, unit_name, unit_factor, product_unit_id, stock_deducted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![sale_id, line.product_id, barcode, snapshot_name, variant, line.quantity,
                price, cost, line_total, unit_name, factor.max(1), unit_id, deducted],
        )?;
        tx.execute(
            "UPDATE products SET stock_qty = stock_qty - ?1, updated_at = ?2 WHERE id = ?3",
            params![deducted, request.recorded_at, line.product_id],
        )?;
    }
    let payment = settle(
        request.method,
        merchandise,
        request.discount,
        request.tendered,
        has_customer,
    )
    .map_err(Error::Payment)?;
    tx.execute(
        "UPDATE sales SET payment_method = ?1, total_amount = ?2, rounding_amount = ?3,
         paid_amount = ?4, debt_amount = ?5, cost_total = ?6 WHERE id = ?7",
        params![
            method_name(payment.method),
            payment.total,
            payment.rounding,
            payment.paid,
            payment.debt,
            cost_total,
            sale_id
        ],
    )?;
    if payment.debt > 0 {
        if let Some(customer) = named_customer {
            let name = normalized_name.as_deref().ok_or(Error::InvalidCustomer)?;
            let customer_id = debt_create::resolve_customer(
                tx,
                customer.debt_type,
                customer.parent_name,
                request.recorded_at,
                name,
                None,
            )?;
            let default_picker: String = tx.query_row(
                "SELECT name FROM customers WHERE id = ?1",
                [customer_id],
                |row| row.get(0),
            )?;
            let picker_name = customer
                .picker_name
                .and_then(trim_note)
                .unwrap_or(&default_picker);
            let mut product_note = customer
                .product_note
                .and_then(trim_note)
                .map(str::to_owned)
                .unwrap_or_else(|| debt_lines.join("\n"));
            truncate_product_note(&mut product_note);
            tx.execute(
                "INSERT INTO debts (customer_id, sale_id, debt_type, amount, picker_name, product_note,
                    occurred_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![customer_id, sale_id, match customer.debt_type {
                    DebtType::Personal => "PERSONAL",
                    DebtType::Company => "COMPANY",
                }, payment.debt, picker_name, product_note, request.occurred_at, request.recorded_at],
            )?;
            tx.execute(
                "UPDATE sales SET customer_id = ?1 WHERE id = ?2",
                params![customer_id, sale_id],
            )?;
            tx.execute(
                "UPDATE customers SET trashed_at = NULL, updated_at = ?1
                 WHERE id = ?2 AND trashed_at IS NOT NULL",
                params![request.recorded_at, customer_id],
            )?;
        } else {
            tx.execute(
                "INSERT INTO debts (customer_id, sale_id, amount, occurred_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![request.customer_id, sale_id, payment.debt, request.occurred_at, request.recorded_at],
            )?;
        }
    }
    Ok(sale_id)
}

fn trim_note(note: &str) -> Option<&str> {
    let note = note.trim_matches(|c: char| c <= ' ');
    (!note.is_empty()).then_some(note)
}

fn truncate_product_note(note: &mut String) {
    if note.encode_utf16().count() <= 2000 {
        return;
    }
    let mut length = 0;
    if let Some((index, _)) = note.char_indices().find(|(_, ch)| {
        length += ch.len_utf16();
        length > 1997
    }) {
        note.truncate(index);
        note.push_str("...");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        seed(&db);
        db
    }

    fn seed(db: &Connection) {
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute_batch(include_str!("../migrations/001_sales_core.sql"))
            .unwrap();
        db.execute_batch(include_str!("../migrations/002_catalog.sql"))
            .unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, created_at, updated_at) VALUES (1, 'Khách thử', '2026-01-01', '2026-01-01');
             INSERT INTO products (id, barcode, name, sell_price, cost_price, stock_qty, created_at, updated_at)
             VALUES (1, 'P01', 'Hàng thử', 1050000, 500000, 1, '2026-01-01', '2026-01-01');"
        ).unwrap();
    }

    fn request(lines: &[Line]) -> Request<'_> {
        Request {
            request_id: "request-1",
            code: "HD-test",
            customer_id: Some(1),
            method: PaymentMethod::Debt,
            discount: 0,
            tendered: 0,
            occurred_at: "2026-01-01T10:00:00",
            recorded_at: "2026-01-01T10:00:00",
            note: None,
            lines,
        }
    }

    const LINE: Line = Line {
        product_id: 1,
        unit_id: None,
        variant_id: None,
        quantity: 2,
        price: None,
    };

    fn scalar(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn repeated_request_keeps_one_sale_and_records_actual_stock_deducted() {
        let mut db = fixture();
        let lines = [LINE];
        let id = checkout(&mut db, request(&lines)).unwrap();
        assert_eq!(checkout(&mut db, request(&lines)).unwrap(), id);
        assert_eq!(scalar(&db, "SELECT count(*) FROM sales"), 1);
        assert_eq!(scalar(&db, "SELECT count(*) FROM debts"), 1);
        assert_eq!(scalar(&db, "SELECT amount FROM debts"), 2_100_000);
        assert_eq!(scalar(&db, "SELECT stock_deducted FROM sale_items"), 1);
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 0);
        let detail = crate::sale_read::get(&mut db, id).unwrap().unwrap();
        assert_eq!(detail.debt_amount, 2_100_000);
        assert!(detail.debt_id.is_some());
        assert_eq!(detail.items.len(), 1);
    }

    #[test]
    fn separate_connections_replay_one_concurrent_request() {
        use std::{
            sync::Barrier,
            thread,
            time::{Duration, SystemTime, UNIX_EPOCH},
        };

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("phuc-son-checkout-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("fixture.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        seed(&db);
        let gate = Barrier::new(2);
        let (first, second) = thread::scope(|scope| {
            let run = || {
                let mut connection = Connection::open(&path).unwrap();
                connection.busy_timeout(Duration::from_secs(5)).unwrap();
                connection
                    .pragma_update(None, "foreign_keys", true)
                    .unwrap();
                gate.wait();
                checkout(&mut connection, request(&[LINE]))
            };
            let first = scope.spawn(run);
            let second = scope.spawn(run);
            (first.join().unwrap(), second.join().unwrap())
        });
        let counts = (
            scalar(&db, "SELECT count(*) FROM sales"),
            scalar(&db, "SELECT count(*) FROM debts"),
            scalar(&db, "SELECT stock_qty FROM products"),
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(first.unwrap(), second.unwrap());
        assert_eq!(counts, (1, 1, 0));
    }

    #[test]
    fn late_debt_insert_failure_rolls_back_sale_items_and_inventory() {
        let mut db = fixture();
        db.execute_batch(
            "CREATE TRIGGER reject_debt BEFORE INSERT ON debts
             BEGIN SELECT RAISE(ABORT, 'fixture debt failure'); END;",
        )
        .unwrap();
        assert!(
            matches!(checkout(&mut db, request(&[LINE])), Err(Error::Database(error)) if error.to_string().contains("fixture debt failure"))
        );
        assert_eq!(scalar(&db, "SELECT count(*) FROM sales"), 0);
        assert_eq!(scalar(&db, "SELECT count(*) FROM sale_items"), 0);
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 1);
    }

    #[test]
    fn explicit_stale_unit_does_not_fall_back() {
        let mut db = fixture();
        assert!(matches!(
            checkout(
                &mut db,
                request(&[Line {
                    unit_id: Some(99),
                    ..LINE
                }])
            ),
            Err(Error::StaleUnit)
        ));
        assert_eq!(scalar(&db, "SELECT count(*) FROM sales"), 0);
    }

    #[test]
    fn invalid_debt_amount_rolls_back_inventory() {
        let mut db = fixture();
        let lines = [LINE];
        let mut sale = request(&lines);
        sale.method = PaymentMethod::Transfer;
        sale.tendered = 2_000_001;
        assert!(matches!(
            checkout(&mut db, sale),
            Err(Error::Payment(SettlementError::DebtBelowMinimum))
        ));
        assert_eq!(scalar(&db, "SELECT count(*) FROM sales"), 0);
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 1);
    }
}
