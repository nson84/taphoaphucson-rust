#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rusqlite::{Connection, TransactionBehavior};
use std::{path::Path, time::Duration};
#[cfg(windows)]
use tauri::Emitter;
use tauri::Manager;

mod auth_read;
mod auth_session;
mod backup_archive;
mod backup_crypto;
mod backup_db;
#[cfg(windows)]
mod backup_ipc;
#[cfg(windows)]
mod backup_key;
#[cfg(windows)]
mod backup_r2;
mod bank_qr;
mod bootstrap;
mod card_products;
mod checkout;
mod customer_read;
mod debt_create;
mod debt_pay;
mod debt_qr;
mod debt_qr_ipc;
mod debt_read;
mod debt_unpay;
mod inventory_settings;
mod pin_change;
mod preview_ipc;
mod product_images;
mod product_ipc;
mod product_manage;
mod product_name_lookup;
mod product_read;
mod product_write;
mod profile_lock;
#[cfg(windows)]
mod restore_profile;
mod sale_cancel;
mod sale_read;
mod sale_read_ipc;
mod sale_replace;
mod sale_report;
mod sale_write_ipc;
mod summary_read;
mod trash;

const MIGRATIONS: [&str; 3] = [
    include_str!("../migrations/001_sales_core.sql"),
    include_str!("../migrations/002_catalog.sql"),
    include_str!("../migrations/003_accounts_and_payments.sql"),
];

fn open_preview(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "FULL")?;
    Ok(db)
}

fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
    apply_migrations(db, &MIGRATIONS)
}

fn apply_migrations(db: &mut Connection, migrations: &[&str]) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: usize = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > migrations.len() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for (index, sql) in migrations.iter().enumerate().skip(version) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index + 1)?;
    }
    tx.commit()
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let preview_path = dir.join("migration-preview.sqlite3");
            #[cfg(debug_assertions)]
            let preview_path = match std::env::var_os("PHUC_SON_TEST_DB") {
                Some(path) => {
                    let path = std::path::PathBuf::from(path);
                    if !path.is_absolute() || !path.is_file() {
                        return Err("PHUC_SON_TEST_DB phải trỏ tới file fixture đã tồn tại".into());
                    }
                    path
                }
                None => preview_path,
            };
            let root = preview_path.parent().ok_or("Thiếu thư mục dữ liệu")?;
            let lock = profile_lock::ProfileLock::acquire(root)?;
            app.manage(lock);
            let mut db = open_preview(&preview_path)?;
            migrate(&mut db)?;
            #[cfg(windows)]
            let preview_path = if let Some(restored) =
                restore_profile::selected(preview_path.parent().ok_or("Thiếu thư mục dữ liệu")?)?
            {
                if !bootstrap::available(&db)? {
                    return Err("Hồ sơ gốc không còn trống. Dừng để bảo toàn dữ liệu.".into());
                }
                db = open_preview(&restored)?;
                migrate(&mut db)?;
                restored
            } else {
                preview_path
            };
            let data_root = preview_path
                .parent()
                .ok_or("Thiếu thư mục dữ liệu")?
                .to_path_buf();
            #[cfg(windows)]
            {
                let paths = backup_ipc::BackupPaths::new(preview_path, data_root.clone());
                paths.start_schedule();
                app.manage(paths);
                app.manage(backup_ipc::ExitBackup::default());
            }
            app.manage(preview_ipc::PreviewState::new(db));
            app.manage(product_images::ImageRoot(data_root.join("product-images")));
            Ok(())
        })
        .on_window_event(|_window, _event| {
            #[cfg(windows)]
            if let tauri::WindowEvent::CloseRequested { api, .. } = _event {
                api.prevent_close();
                _window
                    .state::<backup_ipc::ExitBackup>()
                    .requested
                    .store(true, std::sync::atomic::Ordering::Release);
                let _ = _window.emit("preview-close-request", ());
            }
        })
        .invoke_handler(tauri::generate_handler![
            preview_ipc::preview_login,
            card_products::preview_card_products,
            preview_ipc::preview_setup_available,
            preview_ipc::preview_setup,
            preview_ipc::preview_username,
            preview_ipc::preview_logout,
            preview_ipc::preview_change_pin,
            preview_ipc::preview_verify_pin,
            preview_ipc::preview_summary,
            preview_ipc::preview_inventory,
            preview_ipc::preview_update_inventory,
            preview_ipc::preview_customer,
            preview_ipc::preview_create_customer,
            preview_ipc::preview_update_customer,
            preview_ipc::preview_delete_customer,
            preview_ipc::preview_customers,
            preview_ipc::preview_create_debt,
            preview_ipc::preview_update_debt,
            preview_ipc::preview_debt,
            preview_ipc::preview_search_debts,
            preview_ipc::preview_delete_debt,
            preview_ipc::preview_customer_debts,
            preview_ipc::preview_pay_customer,
            preview_ipc::preview_pay_debt,
            preview_ipc::preview_pay_batch,
            preview_ipc::preview_unpay_debt,
            debt_qr_ipc::preview_create_debt_qr,
            debt_qr_ipc::preview_mark_debt_qr_used,
            bank_qr::preview_bank_qr,
            bank_qr::preview_bank_qr_update,
            #[cfg(windows)]
            backup_ipc::preview_backup_folder,
            #[cfg(windows)]
            backup_ipc::preview_make_backup,
            #[cfg(windows)]
            backup_ipc::preview_exit,
            #[cfg(windows)]
            backup_ipc::preview_r2_configured,
            #[cfg(windows)]
            backup_ipc::preview_save_r2,
            #[cfg(windows)]
            backup_ipc::preview_list_backups,
            #[cfg(windows)]
            backup_ipc::preview_stage_restore,
            #[cfg(windows)]
            backup_ipc::preview_export_recovery_code,
            #[cfg(windows)]
            backup_ipc::preview_first_restore_folder,
            #[cfg(windows)]
            backup_ipc::preview_first_restore,
            #[cfg(windows)]
            backup_ipc::preview_activate_first_restore,
            preview_ipc::preview_trash,
            product_ipc::preview_products,
            product_ipc::preview_product,
            product_ipc::preview_product_by_barcode,
            product_ipc::preview_product_barcode_check,
            product_ipc::preview_product_code_stats,
            product_manage::preview_rename_product,
            product_manage::preview_delete_product,
            product_manage::preview_delete_fake_codes,
            product_name_lookup::preview_product_name_suggestion,
            product_images::preview_product_image,
            product_images::preview_save_product_image,
            product_images::preview_delete_product_image,
            product_write::preview_create_product,
            product_write::preview_quick_product,
            product_write::preview_update_product,
            sale_report::preview_sale_report,
            sale_read_ipc::preview_sales,
            sale_read_ipc::preview_sale,
            sale_read_ipc::preview_cancel_sale,
            sale_write_ipc::preview_checkout,
            sale_write_ipc::preview_replace_sale
        ])
        .run(tauri::generate_context!())
        .expect("Không thể khởi động bản thử Phúc Sơn");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_can_reopen_and_reject_a_newer_schema() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        for _ in 0..2 {
            migrate(&mut db).unwrap();
        }
        let version: usize = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len());
        db.pragma_update(None, "user_version", version + 1).unwrap();
        assert!(migrate(&mut db).is_err());
    }

    #[test]
    fn upgrades_existing_preview_without_changing_customer_ids() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        for sql in &MIGRATIONS[..2] {
            db.execute_batch(sql).unwrap();
        }
        db.pragma_update(None, "user_version", 2).unwrap();
        db.execute(
            "INSERT INTO customers (id, name, created_at, updated_at)
             VALUES (42, 'Khách thử', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();

        migrate(&mut db).unwrap();

        let name: String = db
            .query_row("SELECT name FROM customers WHERE id = 42", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(name, "Khách thử");
        assert_eq!(
            db.query_row("SELECT count(*) FROM users", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn failed_upgrade_rolls_back_schema_and_version() {
        let mut db = Connection::open_in_memory().unwrap();
        apply_migrations(&mut db, &MIGRATIONS[..1]).unwrap();
        let scripts = [
            MIGRATIONS[0],
            "CREATE TABLE temporary_upgrade (id INTEGER); INSERT INTO missing_table VALUES (1);",
        ];
        assert!(apply_migrations(&mut db, &scripts).is_err());
        let version: i64 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 1);
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name = 'temporary_upgrade'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        migrate(&mut db).unwrap();
    }
}
