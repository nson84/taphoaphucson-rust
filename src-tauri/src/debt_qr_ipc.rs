use crate::{
    debt_qr::{self, DebtQr, Error},
    preview_ipc::PreviewState,
};
use tauri::State;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DebtQrView {
    id: String,
    customer_id: String,
    amount: String,
    code: String,
    transfer_content: String,
    display_content: String,
    qr_image_url: String,
    status: String,
    created_at: String,
}

impl From<DebtQr> for DebtQrView {
    fn from(qr: DebtQr) -> Self {
        Self {
            id: qr.id.to_string(),
            customer_id: qr.customer_id.to_string(),
            amount: format!("{}.{:02}", qr.amount / 100, qr.amount % 100),
            code: qr.code,
            transfer_content: qr.transfer_content,
            display_content: qr.display_content,
            qr_image_url: qr.qr_image_url,
            status: qr.status,
            created_at: qr.created_at,
        }
    }
}

fn error_message(error: Error) -> String {
    match error {
        Error::Disabled => "Chưa bật QR chuyển khoản",
        Error::InvalidConfig => "Cấu hình ngân hàng của cửa hàng chưa hợp lệ",
        Error::MissingCustomer => "Không tìm thấy khách hàng",
        Error::InvalidAmount => "Số tiền phải từ 1.000 đ và là bội số của 500 đ",
        Error::MissingPayment => "Không tìm thấy mã QR",
        Error::InactivePayment => "Mã QR đã hết hiệu lực",
        Error::NoCodeAvailable | Error::Database => "Không thể xử lý mã QR",
    }
    .into()
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[tauri::command]
pub(crate) async fn preview_create_debt_qr(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    amount: i64,
) -> Result<DebtQrView, String> {
    state.with_session(&token, |db| {
        let id = id
            .parse::<i64>()
            .map_err(|_| error_message(Error::MissingCustomer))?;
        let amount = amount
            .checked_mul(100)
            .ok_or_else(|| error_message(Error::InvalidAmount))?;
        debt_qr::create(db, id, amount, &now())
            .map(DebtQrView::from)
            .map_err(error_message)
    })
}

#[tauri::command]
pub(crate) async fn preview_mark_debt_qr_used(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<DebtQrView, String> {
    state.with_session(&token, |db| {
        let id = id
            .parse::<i64>()
            .map_err(|_| error_message(Error::MissingPayment))?;
        debt_qr::mark_used(db, id, &now())
            .map(DebtQrView::from)
            .map_err(error_message)
    })
}
