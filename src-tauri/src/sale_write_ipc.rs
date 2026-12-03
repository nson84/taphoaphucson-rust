use crate::{
    checkout::{self, Line, NamedCustomer},
    debt_create::DebtType,
    preview_ipc::{shop_now, PreviewState},
    sale_cancel, sale_read,
    sale_read_ipc::SaleView,
    sale_replace,
};
use chrono::{Datelike, NaiveDateTime};
use phuc_son_domain::{payment::SettlementError, PaymentMethod};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::Deserialize;
use tauri::State;

const WRITE_ERROR: &str = "Không thể lưu hóa đơn";

#[derive(Deserialize)]
#[serde(untagged)]
enum InputId {
    Text(String),
    Number(i64),
}

impl InputId {
    fn parse(self) -> Result<i64, String> {
        let id = match self {
            Self::Text(value) => value.parse::<i64>().ok(),
            Self::Number(value) if value <= 9_007_199_254_740_991 => Some(value),
            Self::Number(_) => None,
        };
        id.filter(|value| *value > 0)
            .ok_or_else(|| "Mã dữ liệu không hợp lệ".into())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InputLine {
    product_id: InputId,
    qty: i32,
    product_unit_id: Option<InputId>,
    variant_id: Option<InputId>,
    unit_price_minor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaleInput {
    items: Vec<InputLine>,
    payment_method: String,
    paid_amount_minor: String,
    discount_amount_minor: Option<String>,
    customer_name: Option<String>,
    parent_name: Option<String>,
    picker_name: Option<String>,
    debt_type: Option<String>,
    note: Option<String>,
    product_note: Option<String>,
    occurred_at: Option<String>,
    client_request_id: Option<String>,
}

fn parse_amount(value: &str) -> Result<i64, String> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Số tiền không hợp lệ".into());
    }
    value.parse().map_err(|_| "Số tiền không hợp lệ".into())
}

fn check_length(value: Option<&str>, limit: usize, label: &str) -> Result<(), String> {
    if value.is_some_and(|value| value.encode_utf16().count() > limit) {
        return Err(format!("{label} tối đa {limit} ký tự"));
    }
    Ok(())
}

fn code_for_time(tx: &Transaction<'_>, time: NaiveDateTime) -> Result<String, String> {
    let base = format!("HD{}", time.format("%Y%m%d%H%M%S"));
    let mut statement = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM sales WHERE code = ?1)")
        .map_err(|_| WRITE_ERROR.to_owned())?;
    for suffix in 0..=u32::MAX {
        let candidate = if suffix == 0 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        if !statement
            .query_row([&candidate], |row| row.get::<_, bool>(0))
            .map_err(|_| WRITE_ERROR.to_owned())?
        {
            return Ok(candidate);
        }
    }
    Err("Không thể tạo mã hóa đơn".into())
}

fn checkout_error(error: checkout::Error) -> String {
    match error {
        checkout::Error::Database(error) => {
            drop(error);
            WRITE_ERROR
        }
        checkout::Error::InvalidLine => "Số lượng phải dương và đơn giá phải là bội số của 500đ",
        checkout::Error::EmptyCart => "Giỏ hàng không được trống",
        checkout::Error::MissingProduct => "Không tìm thấy hàng hóa hoặc hàng đã ngừng bán",
        checkout::Error::StaleUnit => {
            "Đơn vị tính đã thay đổi. Hãy xóa dòng và thêm lại hàng vào hóa đơn."
        }
        checkout::Error::StaleVariant => {
            "Kiểu dáng đã thay đổi. Hãy xóa dòng và thêm lại hàng vào hóa đơn."
        }
        checkout::Error::InvalidCustomer => "Không tìm thấy khách hàng",
        checkout::Error::AmountOverflow => "Số tiền vượt giới hạn",
        checkout::Error::Payment(error) => match error {
            SettlementError::InvalidAmount => "Số tiền không hợp lệ",
            SettlementError::DiscountExceedsMerchandise => {
                "Giảm giá không được lớn hơn tổng tiền hàng"
            }
            SettlementError::AmountOverflow => "Số tiền vượt giới hạn",
            SettlementError::DebtBelowMinimum => "Khoản nợ không thể dưới 1.000 đ",
            SettlementError::InvalidDebtIncrement => "Số tiền nợ phải là bội số của 500 đ",
            SettlementError::DebtAboveMaximum => "Số tiền nợ tối đa là 10.000.000 đ",
            SettlementError::CustomerRequired => "Bán nợ cần chọn / nhập khách hàng",
        },
    }
    .into()
}

fn replace_error(error: sale_replace::Error) -> String {
    match error {
        sale_replace::Error::Checkout(error) => checkout_error(error),
        sale_replace::Error::Cancel(sale_cancel::Error::Database(error))
        | sale_replace::Error::Database(error) => {
            drop(error);
            WRITE_ERROR.into()
        }
        sale_replace::Error::Cancel(error) => error.to_string(),
    }
}

fn write(
    db: &mut Connection,
    old_id: Option<i64>,
    input: SaleInput,
    now: NaiveDateTime,
) -> Result<SaleView, String> {
    let method = match input.payment_method.as_str() {
        "CASH" => PaymentMethod::Cash,
        "TRANSFER" => PaymentMethod::Transfer,
        "CARD" => PaymentMethod::Card,
        "WALLET" => PaymentMethod::Wallet,
        "DEBT" => PaymentMethod::Debt,
        "MIXED" => PaymentMethod::Mixed,
        _ => return Err("Phương thức thanh toán không hợp lệ".into()),
    };
    let debt_type = match input.debt_type.as_deref() {
        None | Some("PERSONAL") => DebtType::Personal,
        Some("COMPANY") => DebtType::Company,
        _ => return Err("Loại nợ không hợp lệ".into()),
    };
    let tendered = parse_amount(&input.paid_amount_minor)?;
    let discount = input
        .discount_amount_minor
        .as_deref()
        .map(parse_amount)
        .transpose()?
        .unwrap_or(0);
    let occurred_at = input
        .occurred_at
        .as_deref()
        .map(|value| -> Result<NaiveDateTime, String> {
            let date = value
                .parse::<NaiveDateTime>()
                .map_err(|_| "Ngày giờ không hợp lệ".to_owned())?;
            if !(1000..=9999).contains(&date.year()) {
                return Err("Ngày giờ không hợp lệ".into());
            }
            Ok(date)
        })
        .transpose()?
        .unwrap_or(now);
    check_length(input.customer_name.as_deref(), 80, "Tên khách")?;
    check_length(input.parent_name.as_deref(), 80, "Tham chiếu")?;
    check_length(input.picker_name.as_deref(), 80, "Tên người lấy")?;
    check_length(input.note.as_deref(), 500, "Ghi chú")?;
    check_length(input.product_note.as_deref(), 2000, "Ghi chú sản phẩm")?;
    check_length(input.client_request_id.as_deref(), 64, "Mã yêu cầu")?;
    if input.items.is_empty() {
        return Err(checkout_error(checkout::Error::EmptyCart));
    }
    let lines: Vec<_> = input
        .items
        .into_iter()
        .map(|line| {
            if line.qty < 1 {
                return Err("Số lượng tối thiểu là 1".to_owned());
            }
            Ok(Line {
                product_id: line.product_id.parse()?,
                unit_id: line.product_unit_id.map(InputId::parse).transpose()?,
                variant_id: line.variant_id.map(InputId::parse).transpose()?,
                quantity: line.qty,
                price: line
                    .unit_price_minor
                    .as_deref()
                    .map(parse_amount)
                    .transpose()?,
            })
        })
        .collect::<Result<_, String>>()?;

    let request_id = input.client_request_id.as_deref().unwrap_or_default();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| WRITE_ERROR.to_owned())?;
    let id = if let Some(existing) =
        checkout::sale_for_request(&tx, request_id).map_err(|_| WRITE_ERROR.to_owned())?
    {
        existing
    } else {
        let code = code_for_time(&tx, occurred_at)?;
        let occurred_at = occurred_at.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
        let recorded_at = now.format("%Y-%m-%dT%H:%M:%S%.f").to_string();
        let request = checkout::Request {
            request_id,
            code: &code,
            customer_id: None,
            method,
            discount,
            tendered,
            occurred_at: &occurred_at,
            recorded_at: &recorded_at,
            note: input
                .note
                .as_deref()
                .map(str::trim)
                .filter(|note| !note.is_empty()),
            lines: &lines,
        };
        let customer = input.customer_name.as_deref().map(|name| NamedCustomer {
            name,
            parent_name: input.parent_name.as_deref(),
            picker_name: input.picker_name.as_deref(),
            product_note: input.product_note.as_deref(),
            debt_type,
        });
        if let Some(old_id) = old_id {
            sale_replace::replace_in_transaction(&tx, old_id, request, customer)
                .map_err(replace_error)?
        } else {
            checkout::checkout_in_transaction(&tx, request, customer).map_err(checkout_error)?
        }
    };
    let sale = sale_read::get_in_snapshot(&tx, id)
        .map_err(|_| WRITE_ERROR.to_owned())?
        .ok_or_else(|| WRITE_ERROR.to_owned())?;
    tx.commit().map_err(|_| WRITE_ERROR.to_owned())?;
    Ok(sale.into())
}

#[tauri::command]
pub(crate) async fn preview_checkout(
    state: State<'_, PreviewState>,
    token: String,
    input: SaleInput,
) -> Result<SaleView, String> {
    state.with_session(&token, |db| {
        write(db, None, input, shop_now().naive_local())
    })
}

#[tauri::command]
pub(crate) async fn preview_replace_sale(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    input: SaleInput,
) -> Result<SaleView, String> {
    state.with_session(&token, |db| {
        let id = InputId::Text(id).parse()?;
        write(db, Some(id), input, shop_now().naive_local())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn now() -> NaiveDateTime {
        "2026-01-01T10:00:00".parse().unwrap()
    }

    fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute(
            "INSERT INTO products (id, barcode, name, sell_price, cost_price, stock_qty, created_at, updated_at)
             VALUES (1, 'P01', 'Gạo thử', 1050000, 500000, 6, ?1, ?1)",
            [now().to_string()],
        ).unwrap();
        db
    }

    fn input(key: &str) -> SaleInput {
        SaleInput {
            items: vec![InputLine {
                product_id: InputId::Text("1".into()),
                qty: 1,
                product_unit_id: None,
                variant_id: None,
                unit_price_minor: None,
            }],
            payment_method: "DEBT".into(),
            paid_amount_minor: "0".into(),
            discount_amount_minor: None,
            customer_name: Some(" Công ty thử ".into()),
            parent_name: Some("Chủ công ty".into()),
            picker_name: None,
            debt_type: Some("COMPANY".into()),
            note: Some("Ghi chú thử".into()),
            product_note: None,
            occurred_at: None,
            client_request_id: Some(key.into()),
        }
    }

    #[test]
    fn named_checkout_records_linked_debt_and_sequential_sale_codes() {
        let mut db = fixture();
        write(&mut db, None, input("first"), now()).unwrap();
        write(&mut db, None, input("second"), now()).unwrap();
        write(&mut db, None, input("first"), now()).unwrap();
        let first = sale_read::get(&mut db, 1).unwrap().unwrap();
        let second = sale_read::get(&mut db, 2).unwrap().unwrap();
        assert_eq!(first.code, "HD20260101100000");
        assert_eq!(second.code, "HD20260101100000-1");
        assert_eq!(first.customer_id, second.customer_id);
        assert_eq!(first.debt_amount, 1_100_000);
        let fields: (String, String, String) = db
            .query_row(
                "SELECT debt_type, picker_name, product_note FROM debts WHERE sale_id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            fields,
            ("COMPANY".into(), "Công ty thử".into(), "-Gạo thử x1".into())
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM sales", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn fully_paid_sale_does_not_create_an_unused_customer() {
        let mut db = fixture();
        let mut sale = input("paid");
        sale.payment_method = "TRANSFER".into();
        sale.paid_amount_minor = "1050000".into();
        write(&mut db, None, sale, now()).unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM customers", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        let sale = sale_read::get(&mut db, 1).unwrap().unwrap();
        assert!(sale.customer_id.is_none());
        assert_eq!(sale.total_amount, 1_050_000);
    }

    #[test]
    fn named_replacement_failure_restores_original_debt_and_stock() {
        let mut db = fixture();
        write(&mut db, None, input("first"), now()).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_debt BEFORE INSERT ON debts
             BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
        )
        .unwrap();
        let mut replacement = input("replace");
        replacement.customer_name = Some("Khách mới".into());
        assert_eq!(
            write(&mut db, Some(1), replacement, now()).unwrap_err(),
            WRITE_ERROR
        );
        let old = sale_read::get(&mut db, 1).unwrap().unwrap();
        assert!(old.cancelled_at.is_none());
        assert!(old.debt_id.is_some());
        let counts: (i64, i64) = db
            .query_row(
                "SELECT (SELECT count(*) FROM customers), stock_qty FROM products WHERE id = ?1",
                params![1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, 5));
    }
}
