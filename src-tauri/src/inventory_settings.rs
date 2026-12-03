use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

const ENABLED_KEY: &str = "low_stock_alert_enabled";
const THRESHOLD_KEY: &str = "low_stock_threshold";
const DEFAULT_THRESHOLD: i32 = 10;
const MIN_THRESHOLD: i32 = 1;
const MAX_THRESHOLD: i32 = 9999;

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryAlert {
    pub enabled: bool,
    pub threshold: i32,
    pub low_stock_count: i64,
}

#[derive(Debug)]
pub enum UpdateError {
    InvalidThreshold,
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for UpdateError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidThreshold => formatter.write_str("Ngưỡng tồn kho phải từ 1 đến 9999"),
            Self::Database(_) => formatter.write_str("Không thể lưu cài đặt tồn kho"),
        }
    }
}

impl std::error::Error for UpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidThreshold => None,
            Self::Database(error) => Some(error),
        }
    }
}

pub fn get(db: &mut Connection) -> rusqlite::Result<InventoryAlert> {
    let tx = db.transaction()?;
    let alert = read_alert(&tx)?;
    tx.commit()?;
    Ok(alert)
}

pub fn update(
    db: &mut Connection,
    enabled: bool,
    threshold: i32,
) -> Result<InventoryAlert, UpdateError> {
    if !(MIN_THRESHOLD..=MAX_THRESHOLD).contains(&threshold) {
        return Err(UpdateError::InvalidThreshold);
    }

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO shop_settings (setting_key, setting_value) VALUES (?1, ?2), (?3, ?4)
         ON CONFLICT(setting_key) DO UPDATE SET setting_value = excluded.setting_value",
        params![
            ENABLED_KEY,
            enabled.to_string(),
            THRESHOLD_KEY,
            threshold.to_string()
        ],
    )?;
    let alert = read_alert(&tx)?;
    tx.commit()?;
    Ok(alert)
}

fn read_alert(db: &Connection) -> rusqlite::Result<InventoryAlert> {
    let mut setting =
        db.prepare_cached("SELECT setting_value FROM shop_settings WHERE setting_key = ?1")?;
    let enabled: Option<String> = setting
        .query_row([ENABLED_KEY], |row| row.get(0))
        .optional()?;
    let enabled = enabled
        .as_deref()
        .is_none_or(|value| value.eq_ignore_ascii_case("true"));
    let raw_threshold: Option<String> = setting
        .query_row([THRESHOLD_KEY], |row| row.get(0))
        .optional()?;
    let threshold = raw_threshold
        .and_then(|raw| raw.trim_matches(|ch| ch <= '\u{20}').parse::<i32>().ok())
        .map(|value| value.clamp(MIN_THRESHOLD, MAX_THRESHOLD))
        .unwrap_or(DEFAULT_THRESHOLD);
    let low_stock_count = if enabled {
        db.query_row(
            "SELECT COUNT(*) FROM products WHERE active = 1 AND stock_qty > 0 AND stock_qty < ?1",
            [threshold],
            |row| row.get(0),
        )?
    } else {
        0
    };
    Ok(InventoryAlert {
        enabled,
        threshold,
        low_stock_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO products
              (barcode, name, cost_price, sell_price, stock_qty, active, created_at, updated_at)
             VALUES
              ('one', 'Còn ít', 50000, 100000, 1, 1, '2026-11-27', '2026-11-27'),
              ('two', 'Còn chín', 50000, 100000, 9, 1, '2026-11-27', '2026-11-27'),
              ('three', 'Đúng ngưỡng', 50000, 100000, 10, 1, '2026-11-27', '2026-11-27'),
              ('four', 'Chưa nhập tồn', 50000, 100000, 0, 1, '2026-11-27', '2026-11-27'),
              ('five', 'Đã ngưng bán', 50000, 100000, 1, 0, '2026-11-27', '2026-11-27');",
        )
        .unwrap();
        db
    }

    #[test]
    fn counts_active_products_strictly_between_zero_and_threshold() {
        let mut db = fixture();
        assert_eq!(
            get(&mut db).unwrap(),
            InventoryAlert {
                enabled: true,
                threshold: 10,
                low_stock_count: 2
            },
        );
        assert_eq!(update(&mut db, true, 9).unwrap().low_stock_count, 1);
        assert_eq!(update(&mut db, false, 20).unwrap().low_stock_count, 0);
        assert_eq!(
            get(&mut db).unwrap(),
            InventoryAlert {
                enabled: false,
                threshold: 20,
                low_stock_count: 0
            },
        );
    }

    #[test]
    fn validates_writes_and_matches_legacy_threshold_fallback() {
        let mut db = fixture();
        assert!(matches!(
            update(&mut db, false, 10000),
            Err(UpdateError::InvalidThreshold)
        ));
        assert!(get(&mut db).unwrap().enabled);
        db.execute(
            "INSERT INTO shop_settings (setting_key, setting_value) VALUES (?1, 'junk')",
            [THRESHOLD_KEY],
        )
        .unwrap();
        assert_eq!(get(&mut db).unwrap().threshold, 10);
        db.execute(
            "UPDATE shop_settings SET setting_value = ' 10000 ' WHERE setting_key = ?1",
            [THRESHOLD_KEY],
        )
        .unwrap();
        assert_eq!(get(&mut db).unwrap().threshold, 9999);
    }

    #[test]
    fn leaves_both_settings_unchanged_when_the_threshold_write_fails() {
        let mut db = fixture();
        let previous = update(&mut db, true, 9).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_threshold BEFORE UPDATE ON shop_settings
             WHEN NEW.setting_key = 'low_stock_threshold'
             BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
        )
        .unwrap();
        assert!(matches!(
            update(&mut db, false, 7),
            Err(UpdateError::Database(_))
        ));
        assert_eq!(get(&mut db).unwrap(), previous);
    }
}
