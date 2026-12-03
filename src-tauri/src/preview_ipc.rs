use crate::auth_session::{SessionError, Sessions};
use crate::customer_read::{self, CustomerFilter, CustomerView};
use crate::debt_create;
use crate::debt_pay::{self, PaymentTime};
use crate::debt_read::{self, DateFilter, DebtFilter, PaymentFilter};
use crate::inventory_settings::{self, InventoryAlert};
use crate::pin_change::{Error as PinError, PinService};
use crate::summary_read::{self, SummaryFilter};
use crate::{debt_unpay, trash};
use chrono::Datelike;
use phuc_son_domain::attempt_limiter::AttemptError;
use rusqlite::Connection;
use std::{num::NonZeroU32, sync::Mutex, time::Instant};
use tauri::State;
use uuid::Uuid;

pub(crate) struct PreviewState(
    Mutex<(Connection, Sessions, PinService)>,
    std::sync::atomic::AtomicBool,
);

#[tauri::command]
pub(crate) fn preview_setup_available(state: State<'_, PreviewState>) -> Result<bool, String> {
    let db = state.0.lock().map_err(|_| internal_error())?;
    if state.1.load(std::sync::atomic::Ordering::Acquire) {
        return Ok(false);
    }
    crate::bootstrap::available(&db.0).map_err(|_| internal_error())
}

#[tauri::command]
pub(crate) async fn preview_setup(
    state: State<'_, PreviewState>,
    pin: String,
) -> Result<(), String> {
    let pin = zeroize::Zeroizing::new(pin);
    let mut db = state.0.lock().map_err(|_| internal_error())?;
    if state.1.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Hãy mở lại ứng dụng để dùng hồ sơ đã phục hồi".into());
    }
    crate::bootstrap::create(&mut db.0, &pin)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SummaryView {
    total_unpaid: String,
    customer_count: i64,
    customers: Vec<BalanceView>,
    page: u32,
    size: u32,
    total_pages: i64,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BalanceView {
    id: String,
    name: String,
    parent_name: Option<String>,
    company: bool,
    balance: String,
    note: Option<String>,
    created_at: String,
    updated_at: String,
    trashed: bool,
}

impl From<summary_read::Customer> for BalanceView {
    fn from(customer: summary_read::Customer) -> Self {
        Self {
            id: customer.id.to_string(),
            name: customer.name,
            parent_name: customer.parent_name,
            company: customer.company,
            balance: customer.balance.to_string(),
            note: customer.note,
            created_at: customer.created_at,
            updated_at: customer.updated_at,
            trashed: customer.trashed,
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CustomerPageView {
    content: Vec<BalanceView>,
    number: u32,
    size: u32,
    total_elements: i64,
    total_pages: i64,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CustomerOptions {
    query: String,
    page: u32,
    size: u32,
    sort: String,
    name_only: bool,
    suggest: bool,
    filter_personal: bool,
    filter_company: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateDebtInput {
    debt_type: String,
    customer_name: String,
    parent_name: Option<String>,
    picker_name: String,
    amount: i64,
    product_note: Option<String>,
    occurred_at: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreatedDebt {
    id: String,
    customer_id: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DebtView {
    id: String,
    customer_id: String,
    customer_name: String,
    parent_name: Option<String>,
    debt_type: String,
    amount: String,
    product_note: Option<String>,
    picker_name: Option<String>,
    occurred_at: String,
    paid: bool,
    paid_at: Option<String>,
    sale_id: Option<String>,
    created_at: String,
    updated_at: String,
}

impl From<debt_read::Debt> for DebtView {
    fn from(debt: debt_read::Debt) -> Self {
        Self {
            id: debt.id.to_string(),
            customer_id: debt.customer_id.to_string(),
            customer_name: debt.customer_name,
            parent_name: debt.parent_name,
            debt_type: debt.debt_type,
            amount: debt.amount.to_string(),
            product_note: debt.product_note,
            picker_name: debt.picker_name,
            occurred_at: debt.occurred_at,
            paid: debt.paid,
            paid_at: debt.paid_at,
            sale_id: debt.sale_id.map(|id| id.to_string()),
            created_at: debt.created_at,
            updated_at: debt.updated_at,
        }
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct DebtListOptions {
    year: Option<i32>,
    month: Option<i32>,
    day: Option<i32>,
    paid: Option<bool>,
    page: u32,
    size: u32,
    sort: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DebtPageView {
    content: Vec<DebtView>,
    number: u32,
    size: u32,
    total_elements: i64,
    total_pages: i64,
}

pub(crate) fn shop_now() -> chrono::DateTime<chrono::FixedOffset> {
    chrono::Utc::now().with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).unwrap())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrashView {
    total_paid: String,
    customer_count: i64,
    customers: Vec<BalanceView>,
    page: u32,
    size: u32,
    total_pages: i64,
}

#[tauri::command]
pub(crate) async fn preview_trash(
    state: State<'_, PreviewState>,
    token: String,
    query: String,
    page: u32,
    size: u32,
    sort: String,
) -> Result<TrashView, String> {
    state.with_session(&token, |db| {
        let paid_since = (shop_now() - chrono::Duration::days(60))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let result = trash::search(
            db,
            trash::Filter {
                query: &query,
                page,
                size: NonZeroU32::new(size.clamp(1, 100)).unwrap(),
                sort: &sort,
                paid_since: &paid_since,
            },
        )
        .map_err(|_| "Không thể đọc thùng rác công nợ".to_string())?;
        Ok(TrashView {
            total_paid: result.total_paid.to_string(),
            customer_count: result.customer_count,
            customers: result
                .customers
                .into_iter()
                .map(BalanceView::from)
                .collect(),
            page: result.page,
            size: result.size,
            total_pages: result.total_pages,
        })
    })
}

#[tauri::command]
pub(crate) async fn preview_unpay_debt(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    pin: String,
) -> Result<DebtView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, pins) = &mut *state.0.lock().map_err(|_| internal_error())?;
    let now = Instant::now();
    let user = sessions
        .user(token, now)
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    let id = id
        .parse()
        .map_err(|_| "Không tìm thấy khoản nợ".to_string())?;
    pins.verify(db, user, &pin, now)
        .map_err(pin_verification_message)?;
    let now = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
    debt_unpay::unpay_after_pin(db, id, &now)
        .map(DebtView::from)
        .map_err(|error| error.to_string())
}

fn pin_verification_message(error: PinError) -> String {
    match error {
        PinError::Attempt(AttemptError::Locked { retry_seconds }) => {
            format!("Nhập sai quá nhiều lần. Vui lòng thử lại sau {retry_seconds} giây")
        }
        PinError::Attempt(AttemptError::Rejected) => "Mã PIN không đúng".into(),
        PinError::InvalidCurrentPin => "Vui lòng nhập mã PIN".into(),
        _ => "Không thể xác minh mã PIN".into(),
    }
}

#[tauri::command]
pub(crate) async fn preview_verify_pin(
    state: State<'_, PreviewState>,
    token: String,
    pin: String,
) -> Result<(), String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, pins) = &mut *state.0.lock().map_err(|_| internal_error())?;
    let now = Instant::now();
    let user = sessions
        .user(token, now)
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    pins.verify(db, user, &pin, now)
        .map_err(pin_verification_message)
}

fn payment_error(error: debt_pay::Error) -> String {
    use debt_pay::Error::*;
    match error {
        MissingCustomer => "Không tìm thấy khách hàng",
        MissingDebt => "Không tìm thấy khoản nợ",
        AlreadyPaid => "Khoản nợ đã được trả",
        NonPositiveAmount | AmountBelowMinimum => "Số tiền trả nợ phải từ 1.000 đ",
        InvalidAmountIncrement => "Số tiền trả nợ phải là bội số của 500 đ",
        AmountExceedsBalance { balance } => {
            let _ = balance;
            "Số tiền trả vượt quá tổng còn nợ"
        }
        RequiresCascadeConfirmation => "Cần xác nhận trả các khoản nợ khác",
        AmountOverflow | InvalidPaymentTime => "Dữ liệu trả nợ không hợp lệ",
        Database(error) => {
            drop(error);
            "Không thể lưu giao dịch trả nợ"
        }
    }
    .into()
}

#[tauri::command]
pub(crate) async fn preview_pay_customer(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    amount: i64,
) -> Result<(), String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    let id = id
        .parse::<i64>()
        .map_err(|_| "Không tìm thấy khách hàng".to_string())?;
    if amount < 1_000 || amount % 500 != 0 {
        return Err("Số tiền trả nợ phải từ 1.000 đ và là bội số của 500 đ".into());
    }
    let amount = amount
        .checked_mul(100)
        .ok_or_else(|| "Số tiền trả nợ không hợp lệ".to_string())?;
    let now = shop_now();
    let local = now.format("%Y-%m-%dT%H:%M:%S").to_string();
    let utc = now
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    debt_pay::pay_customer_amount(
        db,
        id,
        amount,
        PaymentTime {
            local: &local,
            utc: &utc,
        },
    )
    .map(|_| ())
    .map_err(payment_error)
}

#[tauri::command]
pub(crate) async fn preview_pay_batch(
    state: State<'_, PreviewState>,
    token: String,
    ids: Vec<String>,
) -> Result<BatchPaymentView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    if ids.is_empty() {
        return Err("Danh sách khoản nợ không được trống".into());
    }
    let ids = ids
        .into_iter()
        .map(|id| id.parse::<i64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Khoản nợ không hợp lệ".to_string())?;
    let now = shop_now();
    let local = now.format("%Y-%m-%dT%H:%M:%S").to_string();
    let utc = now
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let paid_count = debt_pay::pay_batch(
        db,
        &ids,
        PaymentTime {
            local: &local,
            utc: &utc,
        },
    )
    .map_err(payment_error)?;
    Ok(BatchPaymentView { paid_count })
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BatchPaymentView {
    paid_count: usize,
}

#[tauri::command]
pub(crate) async fn preview_pay_debt(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    amount: Option<i64>,
    cascade_remainder: bool,
) -> Result<DebtView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    let id = id
        .parse::<i64>()
        .map_err(|_| "Không tìm thấy khoản nợ".to_string())?;
    let amount = amount
        .map(|amount| {
            amount
                .checked_mul(100)
                .ok_or_else(|| "Số tiền trả nợ không hợp lệ".to_string())
        })
        .transpose()?;
    let now = shop_now();
    let local = now.format("%Y-%m-%dT%H:%M:%S").to_string();
    let utc = now
        .to_utc()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    debt_pay::pay_debt(
        db,
        id,
        amount,
        cascade_remainder,
        PaymentTime {
            local: &local,
            utc: &utc,
        },
    )
    .map_err(payment_error)?;
    debt_read::get(db, id)
        .map_err(|_| "Không thể đọc khoản nợ".to_string())?
        .map(DebtView::from)
        .ok_or_else(|| "Không tìm thấy khoản nợ".into())
}

fn delete_debt(db: &mut Connection, id: i64, now: &str) -> Result<(), String> {
    use rusqlite::OptionalExtension;
    let failure = |_| "Không thể xóa khoản nợ".to_string();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(failure)?;
    let (customer_id, sale_id): (i64, Option<i64>) = tx
        .query_row(
            "SELECT customer_id, sale_id FROM debts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(failure)?
        .ok_or("Không tìm thấy khoản nợ")?;
    if sale_id.is_some() {
        return Err(
            "Khoản nợ này thuộc một hóa đơn bán hàng. Hãy hủy hóa đơn thay vì xóa khoản nợ.".into(),
        );
    }
    tx.execute("DELETE FROM debts WHERE id = ?1", [id])
        .map_err(failure)?;
    trash::sync_customer_trash(&tx, customer_id, now).map_err(failure)?;
    tx.commit().map_err(failure)
}

#[tauri::command]
pub(crate) async fn preview_delete_debt(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<(), String> {
    state.with_session(&token, |db| {
        let id = id
            .parse()
            .map_err(|_| "Không tìm thấy khoản nợ".to_string())?;
        let now = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
        delete_debt(db, id, &now)
    })
}

#[tauri::command]
pub(crate) async fn preview_debt(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<DebtView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    let id = id
        .parse::<i64>()
        .map_err(|_| "Không tìm thấy khoản nợ".to_string())?;
    debt_read::get(db, id)
        .map_err(|_| "Không thể đọc khoản nợ".to_string())?
        .map(DebtView::from)
        .ok_or_else(|| "Không tìm thấy khoản nợ".into())
}

#[tauri::command]
pub(crate) async fn preview_search_debts(
    state: State<'_, PreviewState>,
    token: String,
    query: String,
    debt_type: Option<String>,
    page: u32,
    size: u32,
    sort: String,
) -> Result<DebtPageView, String> {
    state.with_session(&token, |db| {
        if debt_type
            .as_deref()
            .is_some_and(|kind| !matches!(kind, "PERSONAL" | "COMPANY"))
        {
            return Err("Loại khoản nợ không hợp lệ".into());
        }
        let size = NonZeroU32::new(size.clamp(1, 100)).unwrap();
        let debt = debt_read::search_unpaid(db, &query, debt_type.as_deref(), page, size, &sort)
            .map_err(|_| "Không thể đọc sổ nợ".to_string())?;
        Ok(DebtPageView {
            content: debt.content.into_iter().map(DebtView::from).collect(),
            number: debt.page,
            size: debt.size,
            total_elements: debt.total_elements,
            total_pages: debt.total_pages,
        })
    })
}

#[tauri::command]
pub(crate) async fn preview_customer_debts(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    options: DebtListOptions,
) -> Result<DebtPageView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    let id = id
        .parse::<i64>()
        .map_err(|_| "Không tìm thấy khách hàng".to_string())?;
    let now = shop_now();
    let cutoff = (now - chrono::Duration::days(60))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let payment = match options.paid {
        Some(true) => PaymentFilter::RecentlyPaid {
            paid_since: &cutoff,
        },
        Some(false) => PaymentFilter::Unpaid,
        None => PaymentFilter::All,
    };
    let page = debt_read::list_by_customer(
        db,
        id,
        DebtFilter {
            date: DateFilter {
                year: options.year,
                month: options.month,
                day: options.day,
            },
            payment,
            page: options.page,
            size: NonZeroU32::new(options.size.clamp(1, 100)).unwrap(),
            sort: &options.sort,
        },
        now.year(),
    )
    .map_err(|error| error.to_string())?;
    Ok(DebtPageView {
        content: page.content.into_iter().map(DebtView::from).collect(),
        number: page.page,
        size: page.size,
        total_elements: page.total_elements,
        total_pages: page.total_pages,
    })
}

#[tauri::command]
pub(crate) async fn preview_create_debt(
    state: State<'_, PreviewState>,
    token: String,
    input: CreateDebtInput,
) -> Result<CreatedDebt, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    create_debt(db, input)
}

fn debt_request<'a>(
    input: &'a CreateDebtInput,
    occurred_at: &'a str,
    recorded_at: &'a str,
    amount_step: i64,
) -> Result<debt_create::Request<'a>, String> {
    use debt_create::DebtType;
    let debt_type = match input.debt_type.as_str() {
        "PERSONAL" => DebtType::Personal,
        "COMPANY" => DebtType::Company,
        _ => return Err("Loại nợ không hợp lệ".into()),
    };
    if input.amount < 1_000 {
        return Err("Khoản nợ không thể dưới 1.000 đ".into());
    }
    if input.amount > 10_000_000 {
        return Err("Số tiền nợ tối đa là 10.000.000 đ".into());
    }
    if input.amount % amount_step != 0 {
        return Err(if amount_step == 500 {
            "Số tiền nợ phải là bội số của 500 đ"
        } else {
            "Số tiền nợ phải là bội số của 1.000 đ"
        }
        .into());
    }
    Ok(debt_create::Request {
        debt_type,
        customer_name: &input.customer_name,
        parent_name: input.parent_name.as_deref(),
        picker_name: &input.picker_name,
        amount: input.amount * 100,
        product_note: input.product_note.as_deref(),
        occurred_at,
        recorded_at,
    })
}

fn debt_occurred_at(value: &str) -> Result<String, String> {
    chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S")
        .map(|date| date.format("%Y-%m-%dT%H:%M:%S").to_string())
        .map_err(|_| "Ngày giờ không hợp lệ".to_string())
}

fn debt_write_error(error: debt_create::Error, fallback: &str) -> String {
    use debt_create::Error;
    match error {
        Error::InvalidCustomer => "Tên khách / công ty không hợp lệ",
        Error::InvalidParent => "Tham chiếu tối đa 80 ký tự",
        Error::InvalidPicker => "Tên người lấy không hợp lệ",
        Error::InvalidAmount => "Số tiền nợ không hợp lệ",
        Error::InvalidProductNote => "Ghi chú sản phẩm tối đa 2000 ký tự",
        Error::NotFound => "Không tìm thấy khoản nợ",
        Error::AlreadyPaid => "Không thể sửa khoản nợ đã trả",
        Error::Database(error) => {
            drop(error);
            fallback
        }
    }
    .to_string()
}

fn create_debt(db: &mut Connection, input: CreateDebtInput) -> Result<CreatedDebt, String> {
    let recorded_at = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let occurred_at = debt_occurred_at(&input.occurred_at)?;
    let request = debt_request(&input, &occurred_at, &recorded_at, 500)?;
    let (id, customer_id) = debt_create::create(db, request)
        .map_err(|error| debt_write_error(error, "Không thể tạo khoản nợ"))?;
    Ok(CreatedDebt {
        id: id.to_string(),
        customer_id: customer_id.to_string(),
    })
}

#[tauri::command]
pub(crate) async fn preview_update_debt(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    input: CreateDebtInput,
) -> Result<DebtView, String> {
    state.with_session(&token, |db| {
        let id = id
            .parse()
            .map_err(|_| "Không tìm thấy khoản nợ".to_string())?;
        let now = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
        let occurred_at = debt_occurred_at(&input.occurred_at)?;
        let request = debt_request(&input, &occurred_at, &now, 1_000)?;
        debt_create::update(db, id, request)
            .map(DebtView::from)
            .map_err(|error| debt_write_error(error, "Không thể sửa khoản nợ"))
    })
}

fn validate_customer(
    name: &str,
    parent: Option<&str>,
    note: Option<&str>,
) -> Result<String, String> {
    let normalized = debt_create::normalize(name);
    if normalized.is_empty() || name.encode_utf16().count() > 80 {
        return Err("Tên khách cần có từ 1 đến 80 ký tự".into());
    }
    if parent.is_some_and(|value| value.encode_utf16().count() > 80) {
        return Err("Tham chiếu tối đa 80 ký tự".into());
    }
    if note.is_some_and(|value| value.encode_utf16().count() > 200) {
        return Err("Ghi chú tối đa 200 ký tự".into());
    }
    Ok(normalized)
}

fn create_customer(
    db: &mut Connection,
    name: &str,
    parent: Option<&str>,
    note: Option<&str>,
) -> Result<BalanceView, String> {
    let normalized = validate_customer(name, parent, note)?;
    let failure = |_| "Không thể tạo khách hàng".to_string();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(failure)?;
    let now = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let id = debt_create::resolve_customer(
        &tx,
        debt_create::DebtType::Personal,
        parent,
        &now,
        &normalized,
        note,
    )
    .map_err(failure)?;
    let customer = customer_read::get(&tx, id, CustomerView::Standard)
        .map_err(failure)?
        .ok_or_else(|| "Không tìm thấy khách hàng vừa tạo".to_string())?;
    tx.commit().map_err(failure)?;
    Ok(customer.into())
}

fn update_customer(
    db: &mut Connection,
    id: i64,
    name: &str,
    parent: Option<&str>,
    note: Option<&str>,
) -> Result<BalanceView, String> {
    let normalized = validate_customer(name, parent, note)?;
    let failure = |_| "Không thể cập nhật khách hàng".to_string();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(failure)?;
    let now = shop_now().format("%Y-%m-%dT%H:%M:%S").to_string();
    let changed = tx
        .execute(
            "UPDATE customers SET name = ?1, note = ?2,
         parent_name = CASE WHEN ?3 IS NULL THEN parent_name ELSE NULLIF(?3, '') END,
         updated_at = ?4 WHERE id = ?5",
            rusqlite::params![normalized, note, parent.map(str::trim), now, id],
        )
        .map_err(failure)?;
    if changed == 0 {
        return Err("Không tìm thấy khách hàng".into());
    }
    let saved = debt_create::merge_customers(&tx, id, &now).map_err(failure)?;
    let customer = customer_read::get(&tx, saved, CustomerView::Standard)
        .map_err(failure)?
        .ok_or("Không tìm thấy khách hàng vừa sửa")?;
    tx.commit().map_err(failure)?;
    Ok(customer.into())
}

#[tauri::command]
pub(crate) async fn preview_update_customer(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    name: String,
    parent_name: Option<String>,
    note: Option<String>,
) -> Result<BalanceView, String> {
    state.with_session(&token, |db| {
        let id = id
            .parse()
            .map_err(|_| "Không tìm thấy khách hàng".to_string())?;
        update_customer(db, id, &name, parent_name.as_deref(), note.as_deref())
    })
}

#[tauri::command]
pub(crate) async fn preview_create_customer(
    state: State<'_, PreviewState>,
    token: String,
    name: String,
    parent_name: Option<String>,
    note: Option<String>,
) -> Result<BalanceView, String> {
    state.with_session(&token, |db| {
        create_customer(db, &name, parent_name.as_deref(), note.as_deref())
    })
}

fn delete_customer(db: &Connection, id: i64) -> Result<(), String> {
    match db.execute("DELETE FROM customers WHERE id = ?1", [id]) {
        Ok(1) => Ok(()),
        Ok(_) => Err("Không tìm thấy khách hàng".into()),
        Err(error)
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) =>
        {
            Err("Không thể xóa khách hàng còn dữ liệu QR liên quan".into())
        }
        Err(_) => Err("Không thể xóa khách hàng".into()),
    }
}

#[tauri::command]
pub(crate) async fn preview_delete_customer(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<(), String> {
    state.with_session(&token, |db| {
        let id = id
            .parse()
            .map_err(|_| "Không tìm thấy khách hàng".to_string())?;
        delete_customer(db, id)
    })
}

#[tauri::command]
pub(crate) async fn preview_customer(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    trash_view: bool,
) -> Result<BalanceView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    let id = id
        .parse::<i64>()
        .map_err(|_| "Không tìm thấy khách hàng".to_string())?;
    let cutoff = (shop_now() - chrono::Duration::days(60))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let view = if trash_view {
        CustomerView::Trash {
            paid_since: &cutoff,
        }
    } else {
        CustomerView::Standard
    };
    customer_read::get(db, id, view)
        .map_err(|_| "Không thể đọc khách hàng".to_string())?
        .map(BalanceView::from)
        .ok_or_else(|| "Không tìm thấy khách hàng".into())
}

#[tauri::command]
pub(crate) async fn preview_customers(
    state: State<'_, PreviewState>,
    token: String,
    options: CustomerOptions,
) -> Result<CustomerPageView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    if options.query.chars().count() > 255 {
        return Err("Từ khóa tối đa 255 ký tự".into());
    }
    let page = customer_read::search(
        db,
        CustomerFilter {
            query: &options.query,
            page: options.page,
            size: NonZeroU32::new(options.size.clamp(1, 100)).unwrap(),
            sort: &options.sort,
            name_only: options.name_only,
            suggest: options.suggest,
            filter_personal: options.filter_personal,
            filter_company: options.filter_company,
        },
    )
    .map_err(|_| "Không thể đọc danh sách khách hàng".to_string())?;
    Ok(CustomerPageView {
        content: page.content.into_iter().map(BalanceView::from).collect(),
        number: page.page,
        size: page.size,
        total_elements: page.total_elements,
        total_pages: page.total_pages,
    })
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct SummaryOptions {
    size: Option<u32>,
    sort: String,
    filter_personal: bool,
    filter_company: bool,
}

#[tauri::command]
pub(crate) async fn preview_summary(
    state: State<'_, PreviewState>,
    token: String,
    query: String,
    page: u32,
    options: Option<SummaryOptions>,
) -> Result<SummaryView, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    summary_for_session(
        db,
        sessions,
        token,
        &query,
        page,
        options.unwrap_or_default(),
        Instant::now(),
    )
}

fn summary_for_session(
    db: &mut Connection,
    sessions: &Sessions,
    token: Uuid,
    query: &str,
    page: u32,
    options: SummaryOptions,
    now: Instant,
) -> Result<SummaryView, String> {
    sessions
        .user(token, now)
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    if query.chars().count() > 255 {
        return Err("Từ khóa tối đa 255 ký tự".into());
    }
    let summary = summary_read::get(
        db,
        SummaryFilter {
            query,
            page,
            size: NonZeroU32::new(options.size.unwrap_or(20).clamp(1, 100)).unwrap(),
            sort: &options.sort,
            filter_personal: options.filter_personal,
            filter_company: options.filter_company,
        },
    )
    .map_err(|_| "Không thể đọc tổng hợp công nợ".to_string())?;
    Ok(SummaryView {
        total_unpaid: summary.total_unpaid.to_string(),
        customer_count: summary.customer_count,
        page: summary.page,
        size: summary.size,
        total_pages: summary.total_pages,
        customers: summary
            .customers
            .into_iter()
            .map(BalanceView::from)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_duplicate_customer_returns_survivor_and_transfers_historical_links() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id,name,parent_name,created_at,updated_at)
             VALUES (1,'Khách A','Mẹ A','c','u'), (2,'Tên khác','Mẹ A','c','u'), (3,'Khách A','Mẹ B','c','u');
             INSERT INTO debts (customer_id,amount,occurred_at,created_at,updated_at) VALUES (2,100000,'o','c','u');
             INSERT INTO sales (customer_id,code,payment_method,total_amount,paid_amount,occurred_at,created_at,updated_at)
             VALUES (2,'sale','CASH',50000,50000,'o','c','u');
             INSERT INTO debt_qr_payments (customer_id,amount,code,transfer_content,qr_image_url,status,created_at)
             VALUES (2,100000,'QR','TEST','test','USED','c');",
        ).unwrap();
        let saved = update_customer(&mut db, 2, "  Khách   A ", None, Some("Ghi chú")).unwrap();
        assert_eq!(saved.id, "1");
        assert_eq!(saved.note.as_deref(), Some("Ghi chú"));
        assert!(customer_read::get(&db, 2, CustomerView::Standard)
            .unwrap()
            .is_none());
        assert!(customer_read::get(&db, 3, CustomerView::Standard)
            .unwrap()
            .is_some());
        for table in ["debts", "sales", "debt_qr_payments"] {
            let linked: i64 = db
                .query_row(&format!("SELECT customer_id FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(linked, 1);
        }
    }

    #[test]
    fn removing_standalone_debt_updates_trash_but_keeps_linked_debt() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id,name,created_at,updated_at) VALUES (1,'Khách thử','c','u');
             INSERT INTO sales (id,code,payment_method,total_amount,paid_amount,occurred_at,created_at,updated_at)
             VALUES (1,'sale','CASH',100000,0,'o','c','u');
             INSERT INTO debts (id,customer_id,sale_id,amount,paid,occurred_at,created_at,updated_at)
             VALUES (1,1,NULL,100000,0,'o','c','u'), (2,1,1,100000,1,'o','c','u');",
        ).unwrap();
        assert!(delete_debt(&mut db, 2, "now")
            .unwrap_err()
            .contains("hóa đơn"));
        delete_debt(&mut db, 1, "now").unwrap();
        assert!(debt_read::get(&db, 1).unwrap().is_none());
        assert_eq!(debt_read::get(&db, 2).unwrap().unwrap().sale_id, Some(1));
        let trashed: String = db
            .query_row("SELECT trashed_at FROM customers WHERE id=1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(trashed, "now");
    }

    #[test]
    fn creating_customer_reuses_identity_and_preserves_nonblank_notes() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        let first =
            create_customer(&mut db, "  Nguyễn   An ", Some("Mẹ A"), Some("Ghi chú")).unwrap();
        let same = create_customer(&mut db, "nguyễn an", Some("  Mẹ A  "), Some(" ")).unwrap();
        assert_eq!(same.id, first.id);
        assert_eq!(same.note.as_deref(), Some("Ghi chú"));
        let changed = create_customer(&mut db, "Nguyễn An", Some("Mẹ A"), Some("Mới")).unwrap();
        assert_eq!(changed.id, first.id);
        assert_eq!(changed.note.as_deref(), Some("Mới"));
        let distinct = create_customer(&mut db, "Nguyễn An", Some("Mẹ B"), None).unwrap();
        assert_ne!(distinct.id, first.id);
        assert!(create_customer(&mut db, " ", None, None).is_err());
    }

    #[test]
    fn deleting_customer_preserves_sale_and_is_atomic_when_qr_blocks_it() {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id,name,created_at,updated_at) VALUES (1,'Khách thử','c','u');
             INSERT INTO debts (customer_id,amount,occurred_at,created_at,updated_at)
             VALUES (1,100000,'o','c','u');
             INSERT INTO sales (customer_id,code,payment_method,total_amount,paid_amount,occurred_at,created_at,updated_at)
             VALUES (1,'sale','CASH',50000,50000,'o','c','u');
             INSERT INTO debt_qr_payments (customer_id,amount,code,transfer_content,qr_image_url,status,created_at)
             VALUES (1,100000,'QR','TEST','test','USED','c');",
        ).unwrap();
        assert!(delete_customer(&db, 1).unwrap_err().contains("QR"));
        assert_eq!(
            db.query_row("SELECT count(*) FROM debts", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        db.execute("DELETE FROM debt_qr_payments", []).unwrap();
        delete_customer(&db, 1).unwrap();
        assert_eq!(
            delete_customer(&db, 1).unwrap_err(),
            "Không tìm thấy khách hàng"
        );
        let sale: (Option<i64>, i64) = db
            .query_row("SELECT customer_id,total_amount FROM sales", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(sale, (None, 50000));
        assert_eq!(
            db.query_row("SELECT count(*) FROM debts", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[cfg(windows)]
    #[test]
    fn unauthenticated_restore_is_limited_to_an_empty_profile() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        let state = PreviewState::new(db);
        assert!(state.require_empty_profile().is_ok());
        state.0.lock().unwrap().0.execute(
            "INSERT INTO customers (name,created_at,updated_at) VALUES ('Khách thử','test','test')",
            [],
        ).unwrap();
        assert!(state.require_empty_profile().is_err());
    }

    #[test]
    fn validates_direct_debt_wire_amount_and_shop_local_date() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        let request = |amount, occurred_at: &str| CreateDebtInput {
            debt_type: "PERSONAL".into(),
            customer_name: "Khách thử".into(),
            parent_name: None,
            picker_name: "Người lấy thử".into(),
            amount,
            product_note: None,
            occurred_at: occurred_at.into(),
        };
        assert!(create_debt(&mut db, request(1_250, "2026-02-28T09:30:00")).is_err());
        assert!(create_debt(&mut db, request(1_500, "2026-02-30T09:30:00")).is_err());
        let created = create_debt(&mut db, request(1_500, "2026-02-28T09:30:00")).unwrap();
        let row: (i64, String) = db
            .query_row(
                "SELECT amount, occurred_at FROM debts WHERE id = ?1 AND customer_id = ?2",
                [&created.id, &created.customer_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, (150_000, "2026-02-28T09:30:00".into()));
    }

    #[test]
    fn summary_requires_a_live_session_and_preserves_large_amounts() {
        let mut db = Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO users (id, username, password_hash, created_at) VALUES (1, 'fixture', ?1, '2026-01-01')",
            [bcrypt::hash("fixture-password", 4).unwrap()],
        ).unwrap();
        db.execute_batch(
            "INSERT INTO customers (id, name, created_at, updated_at) VALUES (1, 'Khách thử', '2026-01-01', '2026-01-01');
             INSERT INTO debts (customer_id, amount, occurred_at, created_at, updated_at)
             VALUES (1, 9007199254740993, '2026-01-01', '2026-01-01', '2026-01-01');",
        ).unwrap();
        let now = Instant::now();
        let mut sessions = Sessions::default();
        assert!(summary_for_session(
            &mut db,
            &sessions,
            Uuid::nil(),
            "",
            0,
            SummaryOptions::default(),
            now
        )
        .is_err());
        let token = sessions
            .login(&db, "fixture", "fixture-password", now)
            .unwrap();
        let view = summary_for_session(
            &mut db,
            &sessions,
            token,
            "",
            0,
            SummaryOptions::default(),
            now,
        )
        .unwrap();
        assert_eq!(view.total_unpaid, "9007199254740993");
        assert_eq!(view.customers[0].balance, view.total_unpaid);
        sessions.logout(token);
        assert!(summary_for_session(
            &mut db,
            &sessions,
            token,
            "",
            0,
            SummaryOptions::default(),
            now
        )
        .is_err());
    }
}

impl PreviewState {
    pub(crate) fn new(db: Connection) -> Self {
        Self(
            Mutex::new((db, Sessions::default(), PinService::default())),
            std::sync::atomic::AtomicBool::new(false),
        )
    }

    #[cfg(windows)]
    pub(crate) fn require_empty_profile(&self) -> Result<(), String> {
        let db = self.0.lock().map_err(|_| internal_error())?;
        if self.1.load(std::sync::atomic::Ordering::Acquire)
            || !crate::bootstrap::available(&db.0).map_err(|_| internal_error())?
        {
            return Err("Hồ sơ đã có dữ liệu. Hãy đăng nhập để phục hồi trong Cài đặt.".into());
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn activate_empty_profile(
        &self,
        action: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let db = self.0.lock().map_err(|_| internal_error())?;
        if self.1.load(std::sync::atomic::Ordering::Acquire)
            || !crate::bootstrap::available(&db.0).map_err(|_| internal_error())?
        {
            return Err("Chỉ được kích hoạt ở hồ sơ trống".into());
        }
        action()?;
        self.1.store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn with_verified_pin<T>(
        &self,
        token: &str,
        pin: &str,
        action: impl FnOnce(&mut Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let token = Uuid::parse_str(token).map_err(|_| "Chưa đăng nhập".to_string())?;
        let (db, sessions, pins) = &mut *self.0.lock().map_err(|_| internal_error())?;
        let now = Instant::now();
        let user = sessions
            .user(token, now)
            .ok_or_else(|| "Chưa đăng nhập".to_string())?;
        pins.verify(db, user, pin, now)
            .map_err(pin_verification_message)?;
        action(db)
    }

    pub(crate) fn with_session<T>(
        &self,
        token: &str,
        action: impl FnOnce(&mut Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let token = Uuid::parse_str(token).map_err(|_| "Chưa đăng nhập".to_string())?;
        let (db, sessions, _) = &mut *self.0.lock().map_err(|_| internal_error())?;
        sessions
            .user(token, Instant::now())
            .ok_or_else(|| "Chưa đăng nhập".to_string())?;
        action(db)
    }
}

fn internal_error() -> String {
    "Không thể mở dữ liệu đăng nhập".into()
}

#[tauri::command]
pub(crate) async fn preview_inventory(
    state: State<'_, PreviewState>,
    token: String,
) -> Result<InventoryAlert, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    inventory_settings::get(db).map_err(|_| "Không thể đọc cài đặt tồn kho".into())
}

#[tauri::command]
pub(crate) async fn preview_update_inventory(
    state: State<'_, PreviewState>,
    token: String,
    enabled: bool,
    threshold: i32,
) -> Result<InventoryAlert, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .user(token, Instant::now())
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    inventory_settings::update(db, enabled, threshold).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) async fn preview_login(
    state: State<'_, PreviewState>,
    username: String,
    password: String,
) -> Result<String, String> {
    let (db, sessions, _) = &mut *state.0.lock().map_err(|_| internal_error())?;
    sessions
        .login(db, &username, &password, Instant::now())
        .map(|token| token.to_string())
        .map_err(|error| match error {
            SessionError::InvalidInput => "Vui lòng nhập tài khoản và mật khẩu".into(),
            SessionError::Attempt(AttemptError::Rejected) => "Sai tài khoản hoặc mật khẩu".into(),
            SessionError::Attempt(AttemptError::Locked { retry_seconds }) => {
                format!("Nhập sai quá nhiều lần. Vui lòng thử lại sau {retry_seconds} giây")
            }
            SessionError::Database(error) => {
                drop(error);
                internal_error()
            }
        })
}

#[tauri::command]
pub(crate) fn preview_username(
    state: State<'_, PreviewState>,
    token: String,
) -> Result<String, String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let state = state.0.lock().map_err(|_| internal_error())?;
    state
        .1
        .user(token, Instant::now())
        .map(|identity| identity.username.clone())
        .ok_or_else(|| "Chưa đăng nhập".into())
}

#[tauri::command]
pub(crate) fn preview_logout(state: State<'_, PreviewState>, token: String) -> Result<(), String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    state
        .0
        .lock()
        .map_err(|_| internal_error())?
        .1
        .logout(token);
    Ok(())
}

#[tauri::command]
pub(crate) async fn preview_change_pin(
    state: State<'_, PreviewState>,
    token: String,
    current_pin: String,
    new_pin: String,
) -> Result<(), String> {
    let token = Uuid::parse_str(&token).map_err(|_| "Chưa đăng nhập".to_string())?;
    let (db, sessions, pins) = &mut *state.0.lock().map_err(|_| internal_error())?;
    let now = Instant::now();
    let user = sessions
        .user(token, now)
        .ok_or_else(|| "Chưa đăng nhập".to_string())?;
    pins.change(db, user, &current_pin, &new_pin, now)
        .map_err(|error| match error {
            PinError::InvalidCurrentPin => "Vui lòng nhập mã PIN".into(),
            PinError::InvalidNewPin => "PIN mới phải gồm 4–8 chữ số".into(),
            PinError::MissingUser => "Không tìm thấy tài khoản".into(),
            PinError::Attempt(AttemptError::Rejected) => "PIN hiện tại không đúng".into(),
            PinError::Attempt(AttemptError::Locked { retry_seconds }) => {
                format!("Nhập sai quá nhiều lần. Vui lòng thử lại sau {retry_seconds} giây")
            }
            PinError::Database(error) => {
                drop(error);
                "Không thể lưu mã PIN".into()
            }
            PinError::Hash(error) => {
                drop(error);
                "Không thể lưu mã PIN".into()
            }
        })
}
