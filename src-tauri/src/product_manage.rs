use crate::{preview_ipc::PreviewState, product_ipc::ProductView, product_read};
use phuc_son_domain::barcode::is_valid_gtin;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use tauri::State;

fn rename(
    db: &mut Connection,
    id: i64,
    name: &str,
    now: &str,
) -> Result<product_read::Product, String> {
    if name.trim().is_empty() {
        return Err("Tên hàng không được trống".into());
    }
    if name.encode_utf16().count() > 200 {
        return Err("Tên hàng tối đa 200 ký tự".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(write_error)?;
    tx.execute(
        "UPDATE products SET name = ?1, updated_at = ?2 WHERE id = ?3 AND name <> ?1",
        params![name.trim(), now, id],
    )
    .map_err(write_error)?;
    let updated = product_read::get_in(&tx, id)
        .map_err(write_error)?
        .ok_or_else(|| "Không tìm thấy hàng hóa".to_string())?;
    tx.commit().map_err(write_error)?;
    Ok(updated)
}

fn write_error(_: rusqlite::Error) -> String {
    "Không thể đổi tên hàng hóa".into()
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub(crate) struct FakeCodeDeletion {
    deleted: usize,
    deactivated: usize,
    stripped: usize,
}

fn delete_fake_codes(db: &mut Connection, now: &str) -> rusqlite::Result<FakeCodeDeletion> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // ON DELETE SET NULL preserves the sale-item snapshot and its amounts.
    let deleted = tx.execute("DELETE FROM products WHERE real_barcode = 0", [])?;
    let mut stripped = 0;
    {
        let mut products = tx.prepare(
            "SELECT id, barcode, sku <> barcode FROM products WHERE real_barcode = 1 ORDER BY id",
        )?;
        let mut barcodes =
            tx.prepare("SELECT id, code FROM product_barcodes WHERE product_id = ?1 ORDER BY id")?;
        let mut rows = products.query([])?;
        let mut changes = Vec::new();
        while let Some(product) = rows.next()? {
            let id: i64 = product.get(0)?;
            let barcode: String = product.get(1)?;
            let internal_sku = product.get::<_, Option<bool>>(2)?.unwrap_or(false);
            let mut invalid = Vec::new();
            let mut first_valid = None;
            let mut codes = barcodes.query([id])?;
            while let Some(code) = codes.next()? {
                let value: String = code.get(1)?;
                if is_valid_gtin(Some(&value)) {
                    first_valid.get_or_insert(value);
                } else {
                    invalid.push(code.get::<_, i64>(0)?);
                }
            }
            if !invalid.is_empty() || internal_sku {
                let primary = if is_valid_gtin(Some(&barcode)) {
                    Some(barcode)
                } else {
                    first_valid
                };
                changes.push((id, invalid, primary));
            }
        }
        for (id, invalid, primary) in changes {
            stripped += 1;
            for code_id in invalid {
                tx.execute("DELETE FROM product_barcodes WHERE id = ?1", [code_id])?;
            }
            if let Some(primary) = primary {
                tx.execute(
                    "UPDATE products SET barcode = ?1, sku = ?1, updated_at = ?2
                     WHERE id = ?3 AND (barcode IS NOT ?1 OR sku IS NOT ?1)",
                    params![primary, now, id],
                )?;
                tx.execute(
                    "UPDATE product_barcodes SET kind = CASE WHEN code = ?1 THEN 'PRIMARY' ELSE 'ALT' END
                     WHERE product_id = ?2",
                    params![primary, id],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(FakeCodeDeletion {
        deleted,
        deactivated: 0,
        stripped,
    })
}

#[tauri::command]
pub(crate) async fn preview_delete_fake_codes(
    state: State<'_, PreviewState>,
    token: String,
    pin: String,
) -> Result<FakeCodeDeletion, String> {
    let pin = zeroize::Zeroizing::new(pin);
    state.with_verified_pin(&token, &pin, |db| {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        delete_fake_codes(db, &now).map_err(|_| "Không thể xóa hàng mã ảo".into())
    })
}

fn delete(db: &mut Connection, id: i64, now: &str) -> Result<(), String> {
    let error = |_| "Không thể xóa hàng hóa".to_string();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    let has_sales: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sale_items WHERE product_id = p.id)
             FROM products p WHERE p.id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?
        .ok_or_else(|| "Không tìm thấy hàng hóa".to_string())?;

    if has_sales {
        tx.execute(
            "UPDATE products SET active = 0, updated_at = ?1 WHERE id = ?2 AND active = 1",
            params![now, id],
        )
        .map_err(error)?;
    } else {
        // Java removes only the catalog row and its children here. Keep any
        // unreferenced files until a separate asset cleanup can verify them.
        tx.execute("DELETE FROM products WHERE id = ?1", [id])
            .map_err(error)?;
    }
    tx.commit().map_err(error)
}

#[tauri::command]
pub(crate) async fn preview_rename_product(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    name: String,
) -> Result<ProductView, String> {
    state.with_session(&token, |db| {
        let id = id
            .parse::<i64>()
            .map_err(|_| "Mã hàng hóa không hợp lệ".to_string())?;
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        rename(db, id, &name, &now).map(ProductView::from)
    })
}

#[tauri::command]
pub(crate) async fn preview_delete_product(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<(), String> {
    state.with_session(&token, |db| {
        let id = id
            .parse::<i64>()
            .map_err(|_| "Mã hàng hóa không hợp lệ".to_string())?;
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        delete(db, id, &now)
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
            "INSERT INTO products (id, barcode, sku, name, category, cost_price, sell_price,
              stock_qty, unit, image_filename, created_at, updated_at)
             VALUES (1, 'TEST', 'SKU', 'Tên cũ', 'F', 100001, 150000, 11, 'Cái', 'test.png', 'c', 'u');
             INSERT INTO product_units (product_id, name, factor, sell_price)
             VALUES (1, 'Hộp', 6, 900000);
             INSERT INTO product_variants (product_id, name)
             VALUES (1, 'Đỏ');
             INSERT INTO product_barcodes (product_id, code)
             VALUES (1, 'ALT');",
        ).unwrap();
        db
    }

    #[test]
    fn renames_without_touching_inventory_or_catalog_children() {
        let mut db = fixture();
        let mut expected = product_read::get(&mut db, 1).unwrap().unwrap();
        expected.name = "Tên mới".into();
        expected.updated_at = "updated".into();
        assert_eq!(
            rename(&mut db, 1, "  Tên mới  ", "updated").unwrap(),
            expected
        );
        assert_eq!(rename(&mut db, 1, "Tên mới", "later").unwrap(), expected);
    }

    #[test]
    fn rejects_invalid_names_and_reports_missing_products() {
        let mut db = fixture();
        assert_eq!(
            rename(&mut db, 1, "   ", "updated").unwrap_err(),
            "Tên hàng không được trống"
        );
        assert_eq!(
            rename(&mut db, 1, &"😊".repeat(101), "updated").unwrap_err(),
            "Tên hàng tối đa 200 ký tự"
        );
        assert_eq!(
            rename(&mut db, 99, "Tên", "updated").unwrap_err(),
            "Không tìm thấy hàng hóa"
        );
        assert_eq!(
            product_read::get(&mut db, 1).unwrap().unwrap().name,
            "Tên cũ"
        );
    }

    #[test]
    fn delete_soft_disables_a_product_referenced_by_even_a_cancelled_sale() {
        let mut db = fixture();
        db.execute_batch(
            "INSERT INTO sales (id, code, payment_method, total_amount, paid_amount,
               occurred_at, cancelled_at, created_at, updated_at)
             VALUES (1, 'sale', 'CASH', 150000, 150000, 'o', 'x', 'c', 'u');
             INSERT INTO sale_items (sale_id, product_id, barcode, product_name, qty,
               unit_price, cost_price, line_total)
             VALUES (1, 1, 'TEST', 'Tên lưu', 1, 150000, 100001, 150000);",
        )
        .unwrap();
        let mut expected = product_read::get(&mut db, 1).unwrap().unwrap();
        expected.active = false;
        expected.updated_at = "deleted".into();

        delete(&mut db, 1, "deleted").unwrap();
        delete(&mut db, 1, "later").unwrap();
        assert_eq!(product_read::get(&mut db, 1).unwrap().unwrap(), expected);
        let saved: (i64, String) = db
            .query_row(
                "SELECT product_id, product_name FROM sale_items",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(saved, (1, "Tên lưu".into()));
    }

    #[test]
    fn fake_code_cleanup_rolls_back_on_failure_and_keeps_sale_snapshots() {
        let mut db = fixture();
        db.execute_batch(
            "UPDATE products SET real_barcode = 0 WHERE id = 1;
             INSERT INTO products (id, barcode, sku, name, cost_price, sell_price, real_barcode, created_at, updated_at)
             VALUES (2, 'MY-CODE', 'SKU2', 'Real item', 100, 50000, 1, 'c', 'u');
             INSERT INTO product_barcodes (product_id, code) VALUES (2, 'MY-CODE'), (2, '036000291452');
             INSERT INTO sales (id, code, payment_method, total_amount, paid_amount, occurred_at, created_at, updated_at)
             VALUES (1, 'sale', 'CASH', 150000, 150000, 'o', 'c', 'u');
             INSERT INTO sale_items (sale_id, product_id, barcode, product_name, qty, unit_price, cost_price, line_total)
             VALUES (1, 1, 'TEST', 'Tên lưu', 1, 150000, 100001, 150000);
             CREATE TRIGGER reject_normalize BEFORE UPDATE ON products
             WHEN NEW.id = 2 BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END;",
        ).unwrap();
        assert!(delete_fake_codes(&mut db, "updated").is_err());
        assert!(product_read::get(&mut db, 1).unwrap().is_some());
        db.execute_batch("DROP TRIGGER reject_normalize").unwrap();
        assert_eq!(
            delete_fake_codes(&mut db, "updated").unwrap(),
            FakeCodeDeletion {
                deleted: 1,
                deactivated: 0,
                stripped: 1
            }
        );
        let saved: (Option<i64>, String, String, i64) = db
            .query_row(
                "SELECT product_id, product_name, barcode, line_total FROM sale_items",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(saved, (None, "Tên lưu".into(), "TEST".into(), 150000));
        let real = product_read::get(&mut db, 2).unwrap().unwrap();
        assert_eq!(real.barcode, "036000291452");
        assert_eq!(real.sku.as_deref(), Some("036000291452"));
        assert_eq!(
            delete_fake_codes(&mut db, "later").unwrap(),
            FakeCodeDeletion {
                deleted: 0,
                deactivated: 0,
                stripped: 0
            }
        );
    }

    #[test]
    fn delete_never_sold_product_cascades_and_second_delete_reports_missing() {
        let mut db = fixture();
        delete(&mut db, 1, "deleted").unwrap();
        assert!(product_read::get(&mut db, 1).unwrap().is_none());
        let remaining: i64 = db.query_row(
            "SELECT (SELECT count(*) FROM product_units) + (SELECT count(*) FROM product_variants)
                    + (SELECT count(*) FROM product_barcodes)",
            [],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(
            delete(&mut db, 1, "later").unwrap_err(),
            "Không tìm thấy hàng hóa"
        );
    }
}
