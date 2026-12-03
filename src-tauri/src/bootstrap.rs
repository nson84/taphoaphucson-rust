use rusqlite::{params, Connection, TransactionBehavior};

const DEFAULT_USERNAME: &str = "admin";
const DEFAULT_PASSWORD: &str = "123456";

pub(crate) fn available(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT NOT (EXISTS(SELECT 1 FROM users)
            OR EXISTS(SELECT 1 FROM customers)
            OR EXISTS(SELECT 1 FROM products)
            OR EXISTS(SELECT 1 FROM sales)
            OR EXISTS(SELECT 1 FROM debts)
            OR EXISTS(SELECT 1 FROM card_orders)
            OR EXISTS(SELECT 1 FROM debt_qr_payments)
            OR EXISTS(SELECT 1 FROM shop_settings WHERE setting_key = 'backup_store_uuid'))",
        [],
        |row| row.get(0),
    )
}

pub(crate) fn create(db: &mut Connection, pin: &str) -> Result<(), String> {
    if !(4..=8).contains(&pin.len()) || !pin.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("PIN cần 4–8 chữ số".into());
    }
    let failure = |_| "Không thể khởi tạo tài khoản".to_string();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(failure)?;
    if !available(&tx).map_err(failure)? {
        return Err("Chỉ có thể khởi tạo khi cơ sở dữ liệu còn trống".into());
    }
    let hash = |value| {
        bcrypt::hash(value, 10).map_err(|_| "Không thể bảo vệ thông tin đăng nhập".to_string())
    };
    let password_hash = hash(DEFAULT_PASSWORD)?;
    let pin_hash = hash(pin)?;
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    tx.execute(
        "INSERT INTO users (username, password_hash, pin_hash, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![DEFAULT_USERNAME, password_hash, pin_hash, at],
    )
    .map_err(failure)?;
    crate::card_products::seed_new_profile(&tx, &at).map_err(failure)?;
    tx.commit().map_err(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setup_creates_one_compatible_account_and_refuses_existing_data() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        assert!(available(&db).unwrap());
        assert!(create(&mut db, "123").is_err());
        db.execute(
            "INSERT INTO customers (name,created_at,updated_at) VALUES ('fixture','test','test')",
            [],
        )
        .unwrap();
        assert!(create(&mut db, "1234").is_err());
        db.execute("DELETE FROM customers", []).unwrap();
        create(&mut db, "1234").unwrap();
        let seeded: (i64, i64, i64) = db.query_row(
            "SELECT count(*), count(DISTINCT telco), min(price = denomination * 100) FROM card_products",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(seeded, (12, 3, 1));
        let account = crate::auth_read::authenticate(&db, "admin", "123456")
            .unwrap()
            .unwrap();
        assert!(crate::auth_read::verify_pin(&db, account.id, "1234").unwrap());
        assert!(create(&mut db, "5678").is_err());
        assert!(crate::auth_read::verify_pin(&db, account.id, "1234").unwrap());
    }
}
