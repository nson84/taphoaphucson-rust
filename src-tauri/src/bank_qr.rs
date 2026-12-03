use crate::preview_ipc::PreviewState;
use rusqlite::{Connection, OptionalExtension};
use tauri::State;

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BankQrView {
    enabled: bool,
    bank_bin: String,
    account_no: String,
    account_name: String,
}

fn read(db: &Connection) -> rusqlite::Result<BankQrView> {
    Ok(db
        .query_row(
            "SELECT enabled, bank_bin, account_no, account_name FROM shop_qr_config WHERE id = 1",
            [],
            |row| {
                Ok(BankQrView {
                    enabled: row.get(0)?,
                    bank_bin: row.get(1)?,
                    account_no: row.get(2)?,
                    account_name: row.get(3)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn guard_field(value: &str, max_utf16: usize) -> Result<(), String> {
    if value.trim().is_empty() || value.encode_utf16().count() > max_utf16 {
        return Err("Thông tin ngân hàng không hợp lệ".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn preview_bank_qr(
    state: State<'_, PreviewState>,
    token: String,
) -> Result<BankQrView, String> {
    state.with_session(&token, |db| {
        read(db).map_err(|_| "Không thể đọc cấu hình QR".into())
    })
}

#[tauri::command]
pub(crate) async fn preview_bank_qr_update(
    state: State<'_, PreviewState>,
    token: String,
    bank_bin: String,
    account_no: String,
    account_name: String,
) -> Result<BankQrView, String> {
    state.with_session(&token, |db| {
        // The Java PUT validates the DTO and then ignores it. Imported settings own the destination.
        guard_field(&bank_bin, 20)?;
        guard_field(&account_no, 40)?;
        guard_field(&account_name, 80)?;
        read(db).map_err(|_| "Không thể đọc cấu hình QR".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_profile_does_not_invent_payment_destination() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        assert_eq!(read(&db).unwrap(), BankQrView::default());
        db.execute(
            "INSERT INTO shop_qr_config VALUES(1,1,'999999','fixture-account','Cửa hàng thử','2026-01-01')",
            [],
        ).unwrap();
        assert_eq!(read(&db).unwrap().account_no, "fixture-account");
        assert!(guard_field("  ", 20).is_err());
        assert!(guard_field(&"x".repeat(41), 40).is_err());
    }
}
