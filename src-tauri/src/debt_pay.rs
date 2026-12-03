use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub(crate) struct PaymentTime<'a> {
    /// Validated local calendar time for the store, e.g. 2026-01-01T10:30:05.
    pub local: &'a str,
    /// UTC instant used by the existing QR model, e.g. 2026-01-01T03:30:05Z.
    pub utc: &'a str,
}

#[derive(Debug)]
pub(crate) enum Error {
    Database(rusqlite::Error),
    MissingCustomer,
    MissingDebt,
    AlreadyPaid,
    NonPositiveAmount,
    AmountBelowMinimum,
    InvalidAmountIncrement,
    AmountExceedsBalance { balance: i64 },
    RequiresCascadeConfirmation,
    AmountOverflow,
    InvalidPaymentTime,
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

struct Debt {
    id: i64,
    customer_id: i64,
    amount: i64,
    paid: bool,
    note: Option<String>,
}

fn read_debt(row: &rusqlite::Row<'_>) -> rusqlite::Result<Debt> {
    Ok(Debt {
        id: row.get(0)?,
        customer_id: row.get(1)?,
        amount: row.get(2)?,
        paid: row.get(3)?,
        note: row.get(4)?,
    })
}

fn find_debt(tx: &Transaction<'_>, id: i64) -> Result<Debt, Error> {
    tx.query_row(
        "SELECT id, customer_id, amount, paid, product_note FROM debts WHERE id = ?1",
        [id],
        read_debt,
    )
    .optional()?
    .ok_or(Error::MissingDebt)
}

fn unpaid_balance(tx: &Transaction<'_>, customer_id: i64) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT COALESCE(SUM(amount), 0) FROM debts WHERE customer_id = ?1 AND paid = 0",
        [customer_id],
        |row| row.get(0),
    )
}

fn validate_amount(amount: i64) -> Result<(), Error> {
    if amount <= 0 {
        return Err(Error::NonPositiveAmount);
    }
    if amount < 100_000 {
        return Err(Error::AmountBelowMinimum);
    }
    if amount % 50_000 != 0 {
        return Err(Error::InvalidAmountIncrement);
    }
    Ok(())
}

fn cap_to_balance(tx: &Transaction<'_>, customer_id: i64, amount: i64) -> Result<(), Error> {
    let balance = unpaid_balance(tx, customer_id)?;
    if amount > balance {
        return Err(Error::AmountExceedsBalance { balance });
    }
    Ok(())
}

pub(crate) fn pay_debt(
    db: &mut Connection,
    debt_id: i64,
    amount: Option<i64>,
    cascade: bool,
    now: PaymentTime<'_>,
) -> Result<(), Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let debt = find_debt(&tx, debt_id)?;
    if debt.paid {
        return Err(Error::AlreadyPaid);
    }
    if let Some(amount) = amount {
        validate_amount(amount)?;
        cap_to_balance(&tx, debt.customer_id, amount)?;
        if !cascade && amount > debt.amount {
            return Err(Error::RequiresCascadeConfirmation);
        }
        let remaining = apply_payment(&tx, &debt, amount, now)?;
        if remaining > 0 {
            distribute(&tx, debt.customer_id, remaining, now)?;
        }
    } else {
        mark_paid(&tx, debt.id, now.local)?;
    }
    after_balance_change(&tx, debt.customer_id, now)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn pay_customer_amount(
    db: &mut Connection,
    customer_id: i64,
    amount: i64,
    now: PaymentTime<'_>,
) -> Result<(), Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM customers WHERE id = ?1)",
        [customer_id],
        |row| row.get::<_, bool>(0),
    )?;
    if !exists {
        return Err(Error::MissingCustomer);
    }
    if amount <= 0 {
        return Err(Error::NonPositiveAmount);
    }
    // DebtService rounds customer-level service calls to whole VND before validation.
    let amount = amount.checked_add(50).ok_or(Error::AmountOverflow)? / 100 * 100;
    if amount == 0 {
        return Err(Error::AmountBelowMinimum);
    }
    validate_amount(amount)?;
    cap_to_balance(&tx, customer_id, amount)?;
    distribute(&tx, customer_id, amount, now)?;
    after_balance_change(&tx, customer_id, now)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn pay_batch(
    db: &mut Connection,
    ids: &[i64],
    now: PaymentTime<'_>,
) -> Result<usize, Error> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut count = 0;
    let mut customer_ids = BTreeSet::new();
    for &id in ids {
        let debt = find_debt(&tx, id)?;
        if debt.paid {
            continue;
        }
        mark_paid(&tx, id, now.local)?;
        customer_ids.insert(debt.customer_id);
        count += 1;
    }
    for customer_id in customer_ids {
        after_balance_change(&tx, customer_id, now)?;
    }
    tx.commit()?;
    Ok(count)
}

fn mark_paid(tx: &Transaction<'_>, id: i64, now: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE debts SET paid = 1, paid_at = ?1, updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(())
}

fn distribute(
    tx: &Transaction<'_>,
    customer_id: i64,
    mut remaining: i64,
    now: PaymentTime<'_>,
) -> Result<(), Error> {
    // Materialize before any UPDATE: moving a row's amount while scanning the same
    // ordered SQLite table could otherwise change the statement's traversal.
    let mut statement = tx.prepare(
        "SELECT id, customer_id, amount, paid, product_note FROM debts
         WHERE customer_id = ?1 AND paid = 0 ORDER BY amount ASC, id ASC",
    )?;
    let ordered = statement
        .query_map([customer_id], read_debt)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for debt in ordered {
        if remaining <= 0 {
            break;
        }
        remaining = apply_payment(tx, &debt, remaining, now)?;
    }
    Ok(())
}

fn partial_note(existing: Option<&str>, paid: i64, local: &str) -> Result<String, Error> {
    let (Some(year), Some(month), Some(day), Some(clock)) = (
        local.get(..4),
        local.get(5..7),
        local.get(8..10),
        local.get(11..19),
    ) else {
        return Err(Error::InvalidPaymentTime);
    };
    let rounded_vnd = paid.checked_add(50).ok_or(Error::AmountOverflow)? / 100;
    let digits = rounded_vnd.to_string();
    let mut display_amount = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            display_amount.push(',');
        }
        display_amount.push(digit);
    }
    let entry = format!("Đã trả -{display_amount} đ lúc {day}/{month}/{year} {clock}");
    Ok(match existing.filter(|note| !note.trim().is_empty()) {
        Some(note) => format!("{}\n{entry}", note.trim_matches(|c: char| c <= ' ')),
        None => entry,
    })
}

fn apply_payment(
    tx: &Transaction<'_>,
    debt: &Debt,
    payment: i64,
    now: PaymentTime<'_>,
) -> Result<i64, Error> {
    if payment >= debt.amount {
        mark_paid(tx, debt.id, now.local)?;
        return payment
            .checked_sub(debt.amount)
            .ok_or(Error::AmountOverflow);
    }
    let note = partial_note(debt.note.as_deref(), payment, now.local)?;
    tx.execute(
        "UPDATE debts SET amount = ?1, product_note = ?2, updated_at = ?3 WHERE id = ?4",
        params![debt.amount - payment, note, now.local, debt.id],
    )?;
    Ok(0)
}

fn after_balance_change(
    tx: &Transaction<'_>,
    customer_id: i64,
    now: PaymentTime<'_>,
) -> rusqlite::Result<()> {
    let cleared = unpaid_balance(tx, customer_id)? <= 0;
    let has_paid = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM debts WHERE customer_id = ?1 AND paid = 1)",
        [customer_id],
        |row| row.get::<_, bool>(0),
    )?;
    if cleared {
        crate::debt_qr::mark_customer_active_used(tx, customer_id, now.utc)?;
    }
    if cleared && has_paid {
        tx.execute(
            "UPDATE customers SET trashed_at = ?1, updated_at = ?1
             WHERE id = ?2 AND trashed_at IS NULL",
            params![now.local, customer_id],
        )?;
    } else {
        tx.execute(
            "UPDATE customers SET trashed_at = NULL, updated_at = ?1
             WHERE id = ?2 AND trashed_at IS NOT NULL",
            params![now.local, customer_id],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: PaymentTime<'static> = PaymentTime {
        local: "2026-01-02T10:30:05",
        utc: "2026-01-02T03:30:05Z",
    };

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, created_at, updated_at)
             VALUES (1, 'Khách thử', '2026-01-01', '2026-01-01');
             INSERT INTO debts (id, customer_id, amount, product_note, occurred_at, created_at, updated_at)
             VALUES (1, 1, 300000, '  Gạo  ', '2026-01-01', '2026-01-01', '2026-01-01'),
                    (2, 1, 100000, NULL, '2026-01-01', '2026-01-01', '2026-01-01'),
                    (3, 1, 100000, NULL, '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO debt_qr_payments (customer_id, amount, code, transfer_content, qr_image_url, status, created_at)
             VALUES (1, 500000, 'QR01', 'fixture', 'fixture', 'ACTIVE', '2026-01-01'),
                    (1, 200000, 'QR02', 'fixture', 'fixture', 'SUPERSEDED', '2026-01-01');",
        ).unwrap();
        db
    }

    fn state(db: &Connection, id: i64) -> (i64, bool, Option<String>, Option<String>) {
        db.query_row(
            "SELECT amount, paid, paid_at, product_note FROM debts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
    }

    #[test]
    fn customer_payment_orders_by_amount_and_id_and_formats_partial_note() {
        let mut db = fixture();
        pay_customer_amount(&mut db, 1, 150_000, NOW).unwrap();
        assert_eq!(state(&db, 2), (100_000, true, Some(NOW.local.into()), None));
        assert_eq!(
            state(&db, 3),
            (
                50_000,
                false,
                None,
                Some("Đã trả -500 đ lúc 02/01/2026 10:30:05".into())
            )
        );
        assert_eq!(state(&db, 1).0, 300_000);
        assert!(matches!(
            pay_customer_amount(&mut db, 1, 400_000, NOW),
            Err(Error::AmountExceedsBalance { balance: 350_000 })
        ));
    }

    #[test]
    fn single_debt_requires_confirmation_for_cascade_and_preserves_partial_note() {
        let mut db = fixture();
        assert!(matches!(
            pay_debt(&mut db, 2, Some(350_000), false, NOW),
            Err(Error::RequiresCascadeConfirmation)
        ));
        assert!(!state(&db, 2).1);
        pay_debt(&mut db, 2, Some(350_000), true, NOW).unwrap();
        assert!(state(&db, 2).1);
        assert!(state(&db, 3).1);
        assert_eq!(
            state(&db, 1),
            (
                150_000,
                false,
                None,
                Some("Gạo\nĐã trả -1,500 đ lúc 02/01/2026 10:30:05".into())
            )
        );
        pay_debt(&mut db, 1, None, false, NOW).unwrap();
        assert!(matches!(
            pay_debt(&mut db, 1, None, false, NOW),
            Err(Error::AlreadyPaid)
        ));
    }

    #[test]
    fn batch_rolls_back_missing_row_skips_duplicate_and_marks_active_qr_when_cleared() {
        let mut db = fixture();
        assert!(matches!(
            pay_batch(&mut db, &[1, 100], NOW),
            Err(Error::MissingDebt)
        ));
        assert!(!state(&db, 1).1);
        assert_eq!(pay_batch(&mut db, &[1, 2, 2], NOW).unwrap(), 2);
        assert_eq!(pay_batch(&mut db, &[1, 3], NOW).unwrap(), 1);
        assert_eq!(pay_batch(&mut db, &[1, 2, 3], NOW).unwrap(), 0);
        let qr: (String, String) = db
            .query_row(
                "SELECT status, used_at FROM debt_qr_payments WHERE code = 'QR01'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(qr, ("USED".into(), NOW.utc.into()));
        let superseded: Option<String> = db
            .query_row(
                "SELECT used_at FROM debt_qr_payments WHERE code = 'QR02'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(superseded, None);
        let trashed: String = db
            .query_row("SELECT trashed_at FROM customers WHERE id = 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(trashed, NOW.local);
    }

    #[test]
    fn qr_write_failure_rolls_back_debt_and_trash_changes() {
        let mut db = fixture();
        db.execute_batch(
            "CREATE TRIGGER reject_used BEFORE UPDATE ON debt_qr_payments
             BEGIN SELECT RAISE(ABORT, 'fixture QR failure'); END;",
        )
        .unwrap();
        assert!(matches!(
            pay_batch(&mut db, &[1, 2, 3], NOW),
            Err(Error::Database(error)) if error.to_string().contains("fixture QR failure")
        ));
        assert!(!state(&db, 1).1);
        assert!(!state(&db, 2).1);
        assert!(!state(&db, 3).1);
    }
}
