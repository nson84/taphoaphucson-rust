use crate::{checkout, sale_cancel};
use regex::Regex;
#[cfg(test)]
use rusqlite::{Connection, TransactionBehavior};
use rusqlite::{OptionalExtension, Transaction};
use std::sync::LazyLock;

#[derive(Debug)]
pub(crate) enum Error {
    Database(rusqlite::Error),
    Cancel(sale_cancel::Error),
    Checkout(checkout::Error),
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
            Self::Cancel(error) => write!(formatter, "{error}"),
            Self::Checkout(error) => write!(formatter, "{error:?}"),
        }
    }
}

fn amend_note(old_code: &str, note: Option<&str>) -> String {
    // Java's default \s is ASCII, while (?iu) enables Unicode case folding.
    static REFERENCES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)sửa từ[ \t\n\x0B\x0C\r]+[^ \t\n\x0B\x0C\r]+").unwrap());
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[—–-]+").unwrap());
    static REPEATED_SPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[ \t\n\x0B\x0C\r]{2,}").unwrap());

    let without_refs = REFERENCES.replace_all(note.unwrap_or_default().trim(), "");
    let without_separators = SEPARATORS.replace_all(&without_refs, " ");
    let normalized = REPEATED_SPACE.replace_all(&without_separators, " ");
    let mut composed = format!("Sửa từ {old_code}");
    if !normalized.trim().is_empty() {
        composed.push_str(" — ");
        composed.push_str(normalized.trim());
    }
    if composed.encode_utf16().count() > 500 {
        let mut utf16_len = 0;
        let end = composed
            .char_indices()
            .find(|(_, character)| {
                utf16_len += character.len_utf16();
                utf16_len > 497
            })
            .map(|(byte_index, _)| byte_index)
            .unwrap_or(composed.len());
        composed.truncate(end);
        composed.push_str("...");
    }
    composed
}

#[cfg(test)]
pub(crate) fn replace(
    db: &mut Connection,
    old_id: i64,
    request: checkout::Request<'_>,
) -> Result<i64, Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let id = replace_in_transaction(&tx, old_id, request, None)?;
    tx.commit()?;
    Ok(id)
}

pub(crate) fn replace_in_transaction(
    tx: &Transaction<'_>,
    old_id: i64,
    request: checkout::Request<'_>,
    customer: Option<checkout::NamedCustomer<'_>>,
) -> Result<i64, Error> {
    if let Some(id) = checkout::sale_for_request(tx, request.request_id)? {
        return Ok(id);
    }
    let old_code: String = tx
        .query_row("SELECT code FROM sales WHERE id = ?1", [old_id], |row| {
            row.get(0)
        })
        .optional()?
        .ok_or(Error::Cancel(sale_cancel::Error::MissingSale))?;
    sale_cancel::cancel_in_transaction(tx, old_id, request.recorded_at).map_err(Error::Cancel)?;
    let note = amend_note(&old_code, request.note);
    let new_id = checkout::checkout_in_transaction(
        tx,
        checkout::Request {
            note: Some(&note),
            ..request
        },
        customer,
    )
    .map_err(Error::Checkout)?;
    Ok(new_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use phuc_son_domain::PaymentMethod;

    const LINE: checkout::Line = checkout::Line {
        product_id: 1,
        unit_id: None,
        variant_id: None,
        quantity: 1,
        price: None,
    };

    fn request<'a>(
        code: &'a str,
        key: &'a str,
        lines: &'a [checkout::Line],
    ) -> checkout::Request<'a> {
        checkout::Request {
            code,
            request_id: key,
            lines,
            customer_id: Some(1),
            method: PaymentMethod::Debt,
            discount: 0,
            tendered: 0,
            occurred_at: "2026-01-01T10:00:00",
            recorded_at: "2026-01-01T11:00:00",
            note: Some("SỬA TỪ HD-x — Giao sau"),
        }
    }

    fn fixture() -> (Connection, i64) {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        for ddl in [
            include_str!("../migrations/001_sales_core.sql"),
            include_str!("../migrations/002_catalog.sql"),
        ] {
            db.execute_batch(ddl).unwrap();
        }
        db.execute_batch(
            "INSERT INTO customers (id, name, created_at, updated_at) VALUES (1, 'Khách thử', '2026-01-01', '2026-01-01');
             INSERT INTO products (id, barcode, name, sell_price, cost_price, stock_qty, created_at, updated_at)
             VALUES (1, 'P01', 'Hàng thử', 100000, 50000, 10, '2026-01-01', '2026-01-01');",
        )
        .unwrap();
        let old = checkout::checkout(&mut db, request("HD-old", "old", &[LINE])).unwrap();
        (db, old)
    }

    fn scalar(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn replaces_sale_atomically_and_retries_after_old_sale_was_cancelled() {
        let (mut db, old) = fixture();
        let lines = [checkout::Line {
            quantity: 2,
            ..LINE
        }];
        let new = replace(&mut db, old, request("HD-new", "replace", &lines)).unwrap();
        assert_eq!(
            replace(&mut db, old, request("HD-new", "replace", &lines)).unwrap(),
            new
        );
        assert_ne!(old, new);
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 8);
        assert_eq!(
            scalar(
                &db,
                "SELECT count(*) FROM sales WHERE cancelled_at IS NOT NULL"
            ),
            1
        );
        assert_eq!(scalar(&db, "SELECT count(*) FROM debts"), 1);
        assert_eq!(scalar(&db, "SELECT amount FROM debts"), 200000);
        let note: String = db
            .query_row("SELECT note FROM sales WHERE id = ?1", [new], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(note, "Sửa từ HD-old — Giao sau");
    }

    #[test]
    fn checkout_failure_restores_the_old_sale_stock_and_debt() {
        let (mut db, old) = fixture();
        let invalid = [checkout::Line {
            product_id: 999,
            ..LINE
        }];
        assert!(matches!(
            replace(&mut db, old, request("HD-new", "replace", &invalid)),
            Err(Error::Checkout(checkout::Error::MissingProduct))
        ));
        assert_eq!(scalar(&db, "SELECT stock_qty FROM products"), 9);
        assert_eq!(
            scalar(&db, "SELECT count(*) FROM sales WHERE cancelled_at IS NULL"),
            1
        );
        assert_eq!(scalar(&db, "SELECT count(*) FROM sales"), 1);
        assert_eq!(scalar(&db, "SELECT sale_id FROM debts"), old);
    }

    #[test]
    fn cannot_replace_sale_with_paid_debt() {
        let (mut db, old) = fixture();
        db.execute("UPDATE debts SET paid = 1", []).unwrap();
        assert!(matches!(
            replace(&mut db, old, request("HD-new", "replace", &[LINE])),
            Err(Error::Cancel(sale_cancel::Error::DebtPaid))
        ));
        assert_eq!(scalar(&db, "SELECT count(*) FROM sales"), 1);
    }

    #[test]
    fn duplicate_sale_code_keeps_original_sale() {
        let (mut db, old) = fixture();
        let result = replace(&mut db, old, request("HD-old", "replace", &[LINE]));
        assert!(matches!(
            result,
            Err(Error::Checkout(checkout::Error::Database(_)))
        ));
        assert_eq!(
            scalar(&db, "SELECT count(*) FROM sales WHERE cancelled_at IS NULL"),
            1
        );
    }
}
