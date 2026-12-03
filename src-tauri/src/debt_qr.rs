use icu_normalizer::DecomposingNormalizer;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::{fmt::Write, sync::LazyLock};
use uuid::Uuid;

const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const MAX_AMOUNT: i64 = 999_999_999_999_999;
static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{M}+").unwrap());

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Disabled,
    InvalidConfig,
    MissingCustomer,
    InvalidAmount,
    NoCodeAvailable,
    MissingPayment,
    InactivePayment,
    Database,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

type Result<T> = std::result::Result<T, Error>;

struct Config {
    enabled: bool,
    bank_bin: String,
    account_no: String,
    account_name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DebtQr {
    pub id: i64,
    pub customer_id: i64,
    /// Integer hundredths of VND.
    pub amount: i64,
    pub code: String,
    pub transfer_content: String,
    pub display_content: String,
    pub qr_image_url: String,
    pub status: String,
    pub created_at: String,
}

fn read_config(db: &Connection) -> Result<Config> {
    let config = db
        .query_row(
            "SELECT enabled, bank_bin, account_no, account_name FROM shop_qr_config WHERE id = 1",
            [],
            |row| {
                Ok(Config {
                    enabled: row.get(0)?,
                    bank_bin: row.get(1)?,
                    account_no: row.get(2)?,
                    account_name: row.get(3)?,
                })
            },
        )
        .optional()?
        .ok_or(Error::Disabled)?;
    if !config.enabled {
        return Err(Error::Disabled);
    }
    let safe_segment = |value: &str, max: usize| {
        !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_alphanumeric())
    };
    if !safe_segment(config.bank_bin.trim(), 20)
        || !safe_segment(config.account_no.trim(), 40)
        || config.account_name.trim().is_empty()
        || config.account_name.encode_utf16().count() > 80
    {
        return Err(Error::InvalidConfig);
    }
    Ok(config)
}

fn ascii_upper(raw: &str) -> String {
    let nfd = DecomposingNormalizer::new_nfd().normalize(raw.trim());
    let stripped = MARKS.replace_all(&nfd, "");
    let text = stripped
        .chars()
        .flat_map(|ch| match ch {
            'đ' | 'Đ' => 'D'.to_uppercase(),
            _ => ch.to_uppercase(),
        })
        .map(|ch| {
            if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
                ch
            } else {
                ' '
            }
        })
        .collect::<String>();
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

fn form_encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                encoded.push(char::from(byte))
            }
            b' ' => encoded.push('+'),
            _ => write!(&mut encoded, "%{byte:02X}").unwrap(),
        }
    }
    encoded
}

fn display(ascii_name: &str, amount: &str, code: &str) -> String {
    format!("Khach hang {ascii_name} da thanh toan no {amount} ma {code}")
}

fn random_code() -> String {
    // UUIDv4 exposes six leading, fully random bytes, before fixed bit fields.
    Uuid::new_v4().as_bytes()[..6]
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(byte & 31)]))
        .collect()
}

/// Build a VietQR URL from imported settings without fetching or displaying it.
pub(crate) fn create(
    db: &mut Connection,
    customer_id: i64,
    amount: i64,
    now: &str,
) -> Result<DebtQr> {
    create_with(db, customer_id, amount, now, random_code)
}

fn create_with(
    db: &mut Connection,
    customer_id: i64,
    amount: i64,
    now: &str,
    mut generate: impl FnMut() -> String,
) -> Result<DebtQr> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let config = read_config(&tx)?;
    let name: String = tx
        .query_row(
            "SELECT name FROM customers WHERE id = ?1",
            [customer_id],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::MissingCustomer)?;
    // CreateDebtQrRequest's validator uses 500 VND increments despite its name.
    if !(100_000..=MAX_AMOUNT).contains(&amount) || amount % 50_000 != 0 {
        return Err(Error::InvalidAmount);
    }
    let mut code = None;
    for _ in 0..20 {
        let candidate = generate();
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM debt_qr_payments WHERE code = ?1)",
            [&candidate],
            |row| row.get(0),
        )?;
        if !exists {
            code = Some(candidate);
            break;
        }
    }
    let code = code.ok_or(Error::NoCodeAvailable)?;
    let ascii = ascii_upper(&name);
    let short = ascii.get(..16).unwrap_or(&ascii).trim();
    let transfer_content = if short.is_empty() {
        format!("KH NO {code}")
    } else {
        format!("KH {short} NO {code}")
    };
    let whole_vnd = (amount / 100).to_string();
    let qr_image_url = format!(
        "https://img.vietqr.io/image/{}-{}-qr_only.png?amount={}&addInfo={}&accountName={}",
        config.bank_bin.trim(),
        config.account_no.trim(),
        whole_vnd,
        form_encode(&transfer_content),
        form_encode(config.account_name.trim()),
    );
    if qr_image_url.len() > 500 {
        return Err(Error::InvalidConfig);
    }
    tx.execute(
        "UPDATE debt_qr_payments SET status = 'SUPERSEDED' WHERE customer_id = ?1 AND status = 'ACTIVE'",
        [customer_id],
    )?;
    tx.execute(
        "INSERT INTO debt_qr_payments
         (customer_id, amount, code, transfer_content, qr_image_url, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'ACTIVE', ?6)",
        params![
            customer_id,
            amount,
            code,
            transfer_content,
            qr_image_url,
            now
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(DebtQr {
        id,
        customer_id,
        amount,
        display_content: display(&ascii, &whole_vnd, &code),
        code,
        transfer_content,
        qr_image_url,
        status: "ACTIVE".into(),
        created_at: now.into(),
    })
}

pub(crate) fn mark_used(db: &mut Connection, id: i64, now: &str) -> Result<DebtQr> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (mut payment, name) = tx.query_row(
        "SELECT q.customer_id, q.amount, q.code, q.transfer_content, q.qr_image_url, q.status, q.created_at, c.name
         FROM debt_qr_payments q JOIN customers c ON c.id = q.customer_id WHERE q.id = ?1",
        [id],
        |row| Ok((DebtQr {
            id, customer_id: row.get(0)?, amount: row.get(1)?, code: row.get(2)?,
            transfer_content: row.get(3)?, qr_image_url: row.get(4)?,
            status: row.get(5)?, created_at: row.get(6)?, display_content: String::new(),
        }, row.get::<_, String>(7)?)),
    ).optional()?.ok_or(Error::MissingPayment)?;
    if payment.status != "ACTIVE" {
        return Err(Error::InactivePayment);
    }
    tx.execute(
        "UPDATE debt_qr_payments SET status = 'USED', used_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    tx.commit()?;
    payment.status = "USED".into();
    // Java re-reads DECIMAL(15, 2) when marking used and uses toPlainString.
    let magnitude = payment.amount.unsigned_abs();
    let sign = if payment.amount < 0 { "-" } else { "" };
    let amount = format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100);
    payment.display_content = display(&ascii_upper(&name), &amount, &payment.code);
    Ok(payment)
}

/// For the enclosing debt-payment transaction after it confirms zero balance.
pub(crate) fn mark_customer_active_used(
    tx: &Transaction<'_>,
    customer_id: i64,
    now: &str,
) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE debt_qr_payments SET status = 'USED', used_at = ?1 WHERE customer_id = ?2 AND status = 'ACTIVE'",
        params![now, customer_id],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, created_at, updated_at)
             VALUES (1, 'Đặng Châu', 'c', 'u'), (2, 'Nguyễn Văn Khách', 'c', 'u');",
        )
        .unwrap();
        db
    }

    fn settings(db: &Connection) {
        db.execute_batch(
            "INSERT INTO shop_qr_config (id, enabled, bank_bin, account_no, account_name, updated_at)
             VALUES (1, 1, '000000', 'TEST123', 'Đơn vị thử & Co', 'now');",
        ).unwrap();
    }

    fn status(db: &Connection, id: i64) -> (String, Option<String>) {
        db.query_row(
            "SELECT status, used_at FROM debt_qr_payments WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    #[test]
    fn disabled_without_config_rejects_invalid_path_and_amount() {
        let mut db = db();
        assert_eq!(create(&mut db, 1, 100000, "now"), Err(Error::Disabled));
        settings(&db);
        assert_eq!(create(&mut db, 1, 90000, "now"), Err(Error::InvalidAmount));
        assert_eq!(create(&mut db, 1, 100001, "now"), Err(Error::InvalidAmount));
        assert_eq!(
            create(&mut db, 3, 150000, "now"),
            Err(Error::MissingCustomer)
        );
        db.execute("UPDATE shop_qr_config SET account_no = '../example'", [])
            .unwrap();
        assert_eq!(create(&mut db, 1, 150000, "now"), Err(Error::InvalidConfig));
    }

    #[test]
    fn new_qr_supersedes_only_same_customer_and_used_does_not_pay_debt() {
        let mut db = db();
        settings(&db);
        let first = create_with(&mut db, 1, 150000, "first", || "ABCDEF".into()).unwrap();
        let other = create(&mut db, 2, 100000, "other").unwrap();
        let second = create_with(&mut db, 1, 150000, "second", || "GHJKLM".into()).unwrap();
        assert_eq!(first.transfer_content, "KH DANG CHAU NO ABCDEF");
        assert_eq!(first.qr_image_url, concat!(
            "https://img.vietqr.io/image/000000-TEST123-qr_only.png?amount=1500&addInfo=KH+DANG+CHAU+NO+ABCDEF",
            "&accountName=%C4%90%C6%A1n+v%E1%BB%8B+th%E1%BB%AD+%26+Co",
        ));
        assert_eq!(status(&db, first.id).0, "SUPERSEDED");
        assert_eq!(status(&db, other.id).0, "ACTIVE");
        assert_eq!(
            mark_used(&mut db, first.id, "used"),
            Err(Error::InactivePayment)
        );

        db.execute_batch(
            "INSERT INTO debts (customer_id, amount, occurred_at, created_at, updated_at)
             VALUES (1, 150000, 'o', 'c', 'u');",
        )
        .unwrap();
        let used = mark_used(&mut db, second.id, "used").unwrap();
        assert_eq!(used.status, "USED");
        assert_eq!(
            used.display_content,
            "Khach hang DANG CHAU da thanh toan no 1500.00 ma GHJKLM"
        );
        assert_eq!(status(&db, second.id), ("USED".into(), Some("used".into())));
        assert_eq!(
            db.query_row("SELECT paid FROM debts", [], |row| row.get::<_, i32>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn insert_failure_rolls_back_supersede_and_payment_hook_joins_transaction() {
        let mut db = db();
        settings(&db);
        let first = create_with(&mut db, 1, 100000, "first", || "ABCDEF".into()).unwrap();
        assert_eq!(
            create_with(&mut db, 1, 100000, "new", || "ABCDEF".into()),
            Err(Error::NoCodeAvailable)
        );
        db.execute_batch(
            "CREATE TRIGGER fails_qr_insert BEFORE INSERT ON debt_qr_payments
             BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
        )
        .unwrap();
        assert_eq!(
            create_with(&mut db, 1, 100000, "new", || "JKLMNP".into()),
            Err(Error::Database)
        );
        assert_eq!(status(&db, first.id).0, "ACTIVE");
        {
            let tx = db.transaction().unwrap();
            assert_eq!(mark_customer_active_used(&tx, 1, "used").unwrap(), 1);
            tx.rollback().unwrap();
        }
        assert_eq!(status(&db, first.id).0, "ACTIVE");
    }
}
