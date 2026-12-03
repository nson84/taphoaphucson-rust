use crate::debt_read::{self, Debt};
use rusqlite::{params, Connection, TransactionBehavior};

#[derive(Debug)]
pub(crate) enum Error {
    Database(rusqlite::Error),
    DebtNotFound,
    AlreadyUnpaid,
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Database(_) => "Không thể mở lại khoản nợ",
            Self::DebtNotFound => "Không tìm thấy khoản nợ",
            Self::AlreadyUnpaid => "Khoản nợ đang ở trạng thái còn nợ",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

/// IPC must verify the signed-in user's PIN before executing this mutation.
pub(crate) fn unpay_after_pin(
    db: &mut Connection,
    id: i64,
    local_now: &str,
) -> Result<Debt, Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let debt = debt_read::get(&tx, id)?.ok_or(Error::DebtNotFound)?;
    if !debt.paid {
        return Err(Error::AlreadyUnpaid);
    }
    tx.execute(
        "UPDATE debts SET paid = 0, paid_at = NULL, updated_at = ?1 WHERE id = ?2",
        params![local_now, id],
    )?;

    // Java unpay updates the customer trash flag, but does not reopen used QR codes.
    crate::trash::sync_customer_trash(&tx, debt.customer_id, local_now)?;
    let updated = debt_read::get(&tx, id)?.ok_or(Error::DebtNotFound)?;
    tx.commit()?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-01-02T09:30:00";

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, trashed_at, created_at, updated_at)
             VALUES (1, 'Khách thử', '2026-01-01T10:00:00', '2026-01-01', '2026-01-01');
             INSERT INTO debts (id, customer_id, amount, paid, paid_at, product_note,
                                 occurred_at, created_at, updated_at)
             VALUES (1, 1, 150000, 1, '2026-01-01T10:00:00', 'Ghi chú', '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO debt_qr_payments (customer_id, amount, code, transfer_content, qr_image_url,
                                           status, created_at, used_at)
             VALUES (1, 150000, 'QR01', 'fixture', 'fixture', 'USED', '2026-01-01', '2026-01-01T03:00:00Z');",
        ).unwrap();
        db
    }

    #[test]
    fn reopening_preserves_amount_and_qr_and_removes_customer_from_trash() {
        let mut db = fixture();
        let debt = unpay_after_pin(&mut db, 1, NOW).unwrap();
        assert!(!debt.paid);
        assert_eq!(debt.paid_at, None);
        assert_eq!(debt.amount, 150_000);
        assert_eq!(debt.product_note.as_deref(), Some("Ghi chú"));
        assert_eq!(debt.updated_at, NOW);
        let trashed_at: Option<String> = db
            .query_row("SELECT trashed_at FROM customers", [], |row| row.get(0))
            .unwrap();
        assert_eq!(trashed_at, None);
        let status: String = db
            .query_row("SELECT status FROM debt_qr_payments", [], |row| row.get(0))
            .unwrap();
        assert_eq!(status, "USED");
        assert!(matches!(
            unpay_after_pin(&mut db, 1, NOW),
            Err(Error::AlreadyUnpaid)
        ));
        assert!(matches!(
            unpay_after_pin(&mut db, 2, NOW),
            Err(Error::DebtNotFound)
        ));
    }

    #[test]
    fn customer_update_failure_rolls_back_reopened_debt() {
        let mut db = fixture();
        db.execute_batch(
            "CREATE TRIGGER reject_trash_update BEFORE UPDATE OF trashed_at ON customers
             BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
        )
        .unwrap();
        assert!(matches!(
            unpay_after_pin(&mut db, 1, NOW),
            Err(Error::Database(error)) if error.to_string().contains("fixture write failure")
        ));
        let debt = debt_read::get(&db, 1).unwrap().unwrap();
        assert!(debt.paid);
        assert_eq!(debt.paid_at.as_deref(), Some("2026-01-01T10:00:00"));
    }
}
