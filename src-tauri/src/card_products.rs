use crate::preview_ipc::PreviewState;
use rusqlite::{params, Connection, Transaction};
use tauri::State;

#[derive(serde::Serialize)]
pub(crate) struct CardProduct {
    id: String,
    telco: String,
    denomination: i32,
    price: String,
}

pub(crate) fn seed_new_profile(tx: &Transaction<'_>, created_at: &str) -> rusqlite::Result<()> {
    let has_catalog: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM card_products)", [], |row| {
            row.get(0)
        })?;
    if has_catalog {
        return Ok(());
    }
    let mut insert = tx.prepare(
        "INSERT INTO card_products (telco, denomination, price, created_at) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for telco in ["VIETTEL", "MOBIFONE", "VINAPHONE"] {
        for denomination in [10_000i64, 20_000, 50_000, 100_000] {
            insert.execute(params![telco, denomination, denomination * 100, created_at])?;
        }
    }
    Ok(())
}

fn list(db: &Connection) -> rusqlite::Result<Vec<CardProduct>> {
    let mut statement = db.prepare(
        "SELECT id, telco, denomination, price FROM card_products
         WHERE active = 1 ORDER BY telco ASC, denomination ASC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(CardProduct {
            id: row.get::<_, i64>(0)?.to_string(),
            telco: row.get(1)?,
            denomination: row.get(2)?,
            price: row.get::<_, i64>(3)?.to_string(),
        })
    })?;
    rows.collect()
}

#[tauri::command]
pub(crate) async fn preview_card_products(
    state: State<'_, PreviewState>,
    token: String,
) -> Result<Vec<CardProduct>, String> {
    state.with_session(&token, |db| {
        list(db).map_err(|_| "Không thể đọc danh mục thẻ".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_preserves_a_preexisting_catalog() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO card_products (telco, denomination, price, active, created_at)
             VALUES ('VIETTEL', 10000, 999999, 0, 'imported')",
            [],
        )
        .unwrap();
        crate::bootstrap::create(&mut db, "0391").unwrap();
        let row: (i64, i64, String) = db
            .query_row(
                "SELECT price, active, created_at FROM card_products",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, (999999, 0, "imported".into()));
        assert!(list(&db).unwrap().is_empty());
        assert_eq!(
            db.query_row("SELECT count(*) FROM card_products", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn returns_active_cards_sorted_and_keeps_exact_id_and_price() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO card_products (id,telco,denomination,price,active,created_at) VALUES
              (4,'VIETTEL',20000,2000000,1,'c'),
              (9007199254740993,'MOBIFONE',20000,2000001,1,'c'),
              (5,'MOBIFONE',10000,1000000,1,'c'),
              (6,'MOBIFONE',50000,5000000,0,'c');",
        )
        .unwrap();
        let cards = list(&db).unwrap();
        assert_eq!(
            cards
                .iter()
                .map(|card| card.id.as_str())
                .collect::<Vec<_>>(),
            ["5", "9007199254740993", "4"]
        );
        assert_eq!(cards[1].price, "2000001");
    }
}
