use crate::{
    preview_ipc::{shop_now, PreviewState},
    sale_cancel,
    sale_read::{self, Sale, SaleFilter, SaleItem},
};
use chrono::NaiveDate;
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use tauri::State;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SaleOptions {
    query: Option<String>,
    from: Option<String>,
    to: Option<String>,
    page: Option<u32>,
    size: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SalePageView {
    content: Vec<SaleView>,
    page: u32,
    size: u32,
    total_elements: i64,
    total_pages: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SaleView {
    id: String,
    code: String,
    customer_id: Option<String>,
    customer_name: Option<String>,
    payment_method: String,
    total_amount: String,
    discount_amount: String,
    rounding_amount: String,
    paid_amount: String,
    debt_amount: String,
    cost_total: String,
    profit: String,
    note: Option<String>,
    occurred_at: String,
    cancelled_at: Option<String>,
    debt_id: Option<String>,
    items: Vec<SaleItemView>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SaleItemView {
    id: String,
    product_id: Option<String>,
    barcode: String,
    product_name: String,
    variant_name: Option<String>,
    qty: i32,
    unit_name: Option<String>,
    unit_factor: i32,
    product_unit_id: Option<String>,
    unit_price: String,
    cost_price: String,
    line_total: String,
}

impl From<Sale> for SaleView {
    fn from(sale: Sale) -> Self {
        Self {
            id: sale.id.to_string(),
            code: sale.code,
            customer_id: sale.customer_id.map(|id| id.to_string()),
            customer_name: sale.customer_name,
            payment_method: sale.payment_method,
            total_amount: as_dong(sale.total_amount),
            discount_amount: as_dong(sale.discount_amount),
            rounding_amount: as_dong(sale.rounding_amount),
            paid_amount: as_dong(sale.paid_amount),
            debt_amount: as_dong(sale.debt_amount),
            cost_total: as_dong(sale.cost_total),
            profit: as_dong(sale.profit),
            note: sale.note,
            occurred_at: sale.occurred_at,
            cancelled_at: sale.cancelled_at,
            debt_id: sale.debt_id.map(|id| id.to_string()),
            items: sale.items.into_iter().map(SaleItemView::from).collect(),
            created_at: sale.created_at,
            updated_at: sale.updated_at,
        }
    }
}

impl From<SaleItem> for SaleItemView {
    fn from(item: SaleItem) -> Self {
        Self {
            id: item.id.to_string(),
            product_id: item.product_id.map(|id| id.to_string()),
            barcode: item.barcode,
            product_name: item.product_name,
            variant_name: item.variant_name,
            qty: item.qty,
            unit_name: item.unit_name,
            unit_factor: item.unit_factor,
            product_unit_id: item.product_unit_id.map(|id| id.to_string()),
            unit_price: as_dong(item.unit_price),
            cost_price: as_dong(item.cost_price),
            line_total: as_dong(item.line_total),
        }
    }
}

fn as_dong(amount: i64) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    let absolute = amount.unsigned_abs();
    format!("{sign}{}.{:02}", absolute / 100, absolute % 100)
}

fn sale_id(id: &str) -> Result<i64, String> {
    id.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| "Mã hóa đơn không hợp lệ".into())
}

fn date_bound(value: Option<&str>, exclusive: bool) -> Result<Option<String>, String> {
    let Some(value) = value else { return Ok(None) };
    let invalid = || "Ngày hóa đơn không hợp lệ".to_string();
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| invalid())?;
    let date = if exclusive {
        date.succ_opt().ok_or_else(invalid)?
    } else {
        date
    };
    Ok(Some(date.format("%Y-%m-%dT00:00:00").to_string()))
}

#[tauri::command]
pub(crate) async fn preview_sales(
    state: State<'_, PreviewState>,
    token: String,
    options: Option<SaleOptions>,
) -> Result<SalePageView, String> {
    state.with_session(&token, |db| list_sales(db, options.unwrap_or_default()))
}

fn list_sales(db: &mut Connection, options: SaleOptions) -> Result<SalePageView, String> {
    let from = date_bound(options.from.as_deref(), false)?;
    let to = date_bound(options.to.as_deref(), true)?;
    let size = NonZeroU32::new(options.size.unwrap_or(20))
        .ok_or_else(|| "Số hóa đơn mỗi trang phải lớn hơn 0".to_string())?;
    let page = sale_read::search(
        db,
        SaleFilter {
            query: options.query.as_deref().unwrap_or_default(),
            from: from.as_deref(),
            to_exclusive: to.as_deref(),
            page: options.page.unwrap_or(0),
            size,
        },
    )
    .map_err(|_| "Không thể đọc danh sách hóa đơn".to_string())?;
    Ok(SalePageView {
        content: page.content.into_iter().map(SaleView::from).collect(),
        page: page.page,
        size: page.size,
        total_elements: page.total_elements,
        total_pages: page.total_pages,
    })
}

#[tauri::command]
pub(crate) async fn preview_sale(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<SaleView, String> {
    state.with_session(&token, |db| {
        sale_read::get(db, sale_id(&id)?)
            .map_err(|_| "Không thể đọc hóa đơn".to_string())?
            .map(SaleView::from)
            .ok_or_else(|| "Không tìm thấy hóa đơn".into())
    })
}

#[tauri::command]
pub(crate) async fn preview_cancel_sale(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<SaleView, String> {
    state.with_session(&token, |db| {
        let cancelled_at = shop_now().format("%Y-%m-%dT%H:%M:%S%.f").to_string();
        cancel_sale(db, sale_id(&id)?, &cancelled_at)
    })
}

fn cancel_sale(db: &mut Connection, id: i64, cancelled_at: &str) -> Result<SaleView, String> {
    let unavailable = || "Không thể hủy hóa đơn".to_string();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| unavailable())?;
    sale_cancel::cancel_in_transaction(&tx, id, cancelled_at).map_err(|error| match error {
        sale_cancel::Error::Database(_) => unavailable(),
        business_error => business_error.to_string(),
    })?;
    let sale = sale_read::get_in_snapshot(&tx, id)
        .map_err(|_| unavailable())?
        .ok_or_else(unavailable)?;
    tx.commit().map_err(|_| unavailable())?;
    Ok(SaleView::from(sale))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIG_ID: i64 = 9_007_199_254_740_993;

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO sales (id, code, payment_method, total_amount, paid_amount, cost_total,
                                occurred_at, created_at, updated_at)
             VALUES (?1, 'TEST-LARGE', 'CASH', ?1, ?1, ?1 + 5,
                     '2026-11-27T11:00:00', '2026-11-27', '2026-11-27')",
            [BIG_ID],
        )
        .unwrap();
        db
    }

    #[test]
    fn list_keeps_exact_money_and_id_and_includes_requested_last_day() {
        let mut db = fixture();
        let list = list_sales(
            &mut db,
            SaleOptions {
                to: Some("2026-11-27".into()),
                ..SaleOptions::default()
            },
        )
        .unwrap();
        assert_eq!((list.total_elements, list.total_pages), (1, 1));
        assert_eq!(list.content[0].id, BIG_ID.to_string());
        assert_eq!(list.content[0].total_amount, "90071992547409.93");
        assert_eq!(list.content[0].profit, "-0.05");
        assert_eq!(as_dong(i64::MIN), "-92233720368547758.08");
        assert!(date_bound(Some("2026-02-29"), true).is_err());
    }

    #[test]
    fn cancel_returns_committed_sale_and_rejects_a_retry() {
        let mut db = fixture();
        let now = "2026-11-27T13:00:00";
        let cancelled = cancel_sale(&mut db, BIG_ID, now).unwrap();
        assert_eq!(cancelled.cancelled_at.as_deref(), Some(now));
        assert_eq!(
            sale_read::get(&mut db, BIG_ID)
                .unwrap()
                .unwrap()
                .cancelled_at
                .as_deref(),
            Some(now)
        );
        assert_eq!(
            cancel_sale(&mut db, BIG_ID, now).unwrap_err(),
            "Hóa đơn đã hủy"
        );
    }
}
