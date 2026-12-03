use crate::preview_ipc::PreviewState;
use crate::product_ipc::ProductView;
use crate::product_read::{self, Product};
use phuc_son_domain::barcode::{ean13_from_prefix12, is_valid_gtin};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use std::collections::HashSet;
use tauri::State;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProductInput {
    barcode: Option<String>,
    sku: Option<String>,
    name: String,
    category: Option<String>,
    cost_price: String,
    sell_price: String,
    stock_qty: i32,
    unit: Option<String>,
    units: Option<Vec<UnitInput>>,
    variants: Option<Vec<VariantInput>>,
    extra_barcodes: Option<Vec<Option<String>>>,
    active: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuickProductInput {
    name: String,
    sell_price: String,
    cost_price: Option<String>,
    unit: Option<String>,
}

impl From<QuickProductInput> for ProductInput {
    fn from(value: QuickProductInput) -> Self {
        Self {
            barcode: None,
            sku: None,
            name: value.name,
            category: None,
            cost_price: value.cost_price.unwrap_or_else(|| "0".into()),
            sell_price: value.sell_price,
            stock_qty: 0,
            unit: value.unit,
            units: None,
            variants: None,
            extra_barcodes: None,
            active: Some(true),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnitInput {
    name: String,
    factor: i32,
    sell_price: String,
    cost_price: Option<String>,
    base: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VariantInput {
    id: Option<String>,
    name: String,
    sell_price: Option<String>,
    cost_price: Option<String>,
}

struct Unit {
    name: String,
    factor: i32,
    sell_price: i64,
    cost_price: i64,
    base: bool,
}

struct Variant {
    id: Option<i64>,
    name: String,
    sell_price: Option<i64>,
    cost_price: Option<i64>,
}

#[derive(Debug)]
enum Error {
    Invalid(String),
    Missing,
    Database,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

impl From<Error> for String {
    fn from(value: Error) -> Self {
        match value {
            Error::Invalid(message) => message,
            Error::Missing => "Không tìm thấy hàng hóa".into(),
            Error::Database => "Không thể lưu hàng hóa".into(),
        }
    }
}

type WriteResult<T> = Result<T, Error>;
const MAX_AMOUNT: i64 = 999_999_999_999_999;

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn text<'a>(value: &'a str, label: &str, max: usize) -> WriteResult<&'a str> {
    if value.encode_utf16().count() > max {
        return Err(invalid(format!("{label} tối đa {max} ký tự")));
    }
    Ok(value.trim())
}

fn optional_text<'a>(
    value: Option<&'a str>,
    label: &str,
    max: usize,
) -> WriteResult<Option<&'a str>> {
    value
        .map(|value| text(value, label, max))
        .transpose()
        .map(|value| value.filter(|value| !value.is_empty()))
}

fn required_text<'a>(value: &'a str, label: &str, max: usize) -> WriteResult<&'a str> {
    let value = text(value, label, max)?;
    if value.is_empty() {
        return Err(invalid(format!("{label} không được trống")));
    }
    Ok(value)
}

/// Parse nonnegative VND without rounding or a float intermediate.
fn amount(raw: &str, label: &str, sell: bool) -> WriteResult<i64> {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > 2
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(invalid(format!("{label} không hợp lệ")));
    }
    let fraction = match fraction.as_bytes() {
        [] => 0,
        [a] => i64::from(a - b'0') * 10,
        [a, b] => i64::from(a - b'0') * 10 + i64::from(b - b'0'),
        _ => unreachable!(),
    };
    let value = whole
        .parse::<i64>()
        .ok()
        .and_then(|whole| whole.checked_mul(100))
        .and_then(|value| value.checked_add(fraction))
        .filter(|&value| value <= MAX_AMOUNT)
        .ok_or_else(|| invalid(format!("{label} vượt quá giới hạn")))?;
    if sell && value % 50_000 != 0 {
        return Err(invalid(format!("{label} phải là bội số của 500đ")));
    }
    Ok(value)
}

fn optional_amount(raw: Option<&str>, label: &str, sell: bool) -> WriteResult<Option<i64>> {
    raw.map(|value| amount(value, label, sell)).transpose()
}

fn units(input: &ProductInput) -> WriteResult<Vec<Unit>> {
    let base_cost = amount(&input.cost_price, "Giá vốn", false)?;
    let base_sell = amount(&input.sell_price, "Giá bán", true)?;
    let base_name = optional_text(input.unit.as_deref(), "Đơn vị cơ bản", 40)?.unwrap_or("Cái");
    let Some(requested) = input.units.as_ref().filter(|units| !units.is_empty()) else {
        return Ok(vec![Unit {
            name: base_name.into(),
            factor: 1,
            sell_price: base_sell,
            cost_price: base_cost,
            base: true,
        }]);
    };
    let mut built = Vec::with_capacity(requested.len());
    for unit in requested {
        let name = required_text(&unit.name, "Tên đơn vị", 40)?;
        if unit.factor < 1 {
            return Err(invalid("Hệ số quy đổi phải >= 1"));
        }
        let base = unit.base.unwrap_or(false);
        let factor = if base { 1 } else { unit.factor };
        let cost_price = match optional_amount(unit.cost_price.as_deref(), "Giá vốn đơn vị", false)?
        {
            Some(value) => value,
            None => base_cost
                .checked_mul(i64::from(factor))
                .filter(|&value| value <= MAX_AMOUNT)
                .ok_or_else(|| invalid("Giá vốn đơn vị vượt quá giới hạn"))?,
        };
        built.push(Unit {
            name: name.into(),
            factor,
            sell_price: amount(&unit.sell_price, "Giá bán đơn vị", true)?,
            cost_price,
            base,
        });
    }
    match built.iter().filter(|unit| unit.base).count() {
        0 => {
            // Java promotes the first finished row without recomputing its cost.
            built[0].base = true;
            built[0].factor = 1;
        }
        1 => {}
        _ => return Err(invalid("Chỉ được có đúng 1 đơn vị cơ bản")),
    }
    Ok(built)
}

fn variants(requested: &[VariantInput]) -> WriteResult<Vec<Variant>> {
    requested
        .iter()
        .map(|variant| {
            Ok(Variant {
                id: variant
                    .id
                    .as_deref()
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| invalid("Mã kiểu dáng không hợp lệ"))?,
                name: required_text(&variant.name, "Tên kiểu dáng", 80)?.into(),
                sell_price: optional_amount(variant.sell_price.as_deref(), "Giá bán kiểu", true)?,
                cost_price: optional_amount(variant.cost_price.as_deref(), "Giá vốn kiểu", false)?,
            })
        })
        .collect()
}

fn barcode_taken(db: &Connection, code: &str, exclude: Option<i64>) -> WriteResult<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM products WHERE barcode = ?1 COLLATE NOCASE AND id IS NOT ?2)
             OR EXISTS(SELECT 1 FROM product_barcodes WHERE code = ?1 COLLATE NOCASE AND product_id IS NOT ?2)",
        params![code, exclude],
        |row| row.get(0),
    )?)
}

fn next_barcode(db: &Connection) -> WriteResult<String> {
    let max: Option<String> = db.query_row(
        "SELECT max(barcode) FROM products WHERE barcode LIKE '29%' AND length(barcode) = 13",
        [],
        |row| row.get(0),
    )?;
    let seq = max
        .as_deref()
        .filter(|max| max.len() == 13 && max.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|max| max[2..12].parse::<u64>().ok())
        .unwrap_or(0);
    for offset in 1..=50 {
        let code = ean13_from_prefix12(&format!("29{:010}", seq + offset))
            .ok_or_else(|| invalid("Không cấp được mã nội bộ"))?;
        if !barcode_taken(db, &code, None)? {
            return Ok(code);
        }
    }
    Err(invalid("Không cấp được mã nội bộ"))
}

fn catalog_barcodes<'a>(
    db: &Connection,
    barcode: &'a str,
    sku: &'a str,
    extras: Option<&'a [Option<String>]>,
    id: Option<i64>,
) -> WriteResult<Vec<(&'a str, &'static str)>> {
    if barcode_taken(db, barcode, id)? {
        return Err(invalid("Mã vạch đã tồn tại"));
    }
    let sku_taken: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM products WHERE sku = ?1 COLLATE NOCASE AND id IS NOT ?2)
             OR (?3 AND EXISTS(SELECT 1 FROM product_barcodes WHERE code = ?1 COLLATE NOCASE AND product_id IS NOT ?2))",
        params![sku, id, sku != barcode],
        |row| row.get(0),
    )?;
    if sku_taken || (sku != barcode && sku.eq_ignore_ascii_case(barcode)) {
        return Err(invalid("Mã hàng đã tồn tại"));
    }
    let mut codes = vec![(barcode, "PRIMARY")];
    if sku != barcode {
        codes.push((sku, "SKU"));
    }
    for extra in extras.unwrap_or_default() {
        let Some(code) = optional_text(extra.as_deref(), "Mã vạch phụ", 64)? else {
            continue;
        };
        if codes.iter().any(|&(prior, _)| prior == code) {
            continue;
        }
        if codes
            .iter()
            .any(|&(prior, _)| prior.eq_ignore_ascii_case(code))
            || barcode_taken(db, code, id)?
        {
            return Err(invalid("Mã vạch phụ đã tồn tại"));
        }
        codes.push((code, "ALT"));
    }
    Ok(codes)
}

fn sync_variants(db: &Connection, id: i64, variants: Option<&[Variant]>) -> WriteResult<()> {
    let Some(variants) = variants else {
        return Ok(());
    };
    let mut get_ids = db.prepare("SELECT id FROM product_variants WHERE product_id = ?1")?;
    let mut previous_ids = get_ids
        .query_map([id], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    for (order, variant) in variants.iter().enumerate() {
        let values = params![
            variant.name,
            variant.sell_price,
            variant.cost_price,
            order,
            id
        ];
        if let Some(instance) = variant.id.filter(|known| previous_ids.remove(known)) {
            db.execute(
                "UPDATE product_variants SET name = ?1, sell_price = ?2, cost_price = ?3, sort_order = ?4
                 WHERE product_id = ?5 AND id = ?6",
                params![variant.name, variant.sell_price, variant.cost_price, order, id, instance],
            )?;
        } else {
            db.execute(
                "INSERT INTO product_variants (name, sell_price, cost_price, sort_order, product_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                values,
            )?;
        }
    }
    for removed in previous_ids {
        // Leave the orphaned file for asset migration. Existing variant image
        // paths are preserved, and no filesystem change can outlive a rollback.
        db.execute("DELETE FROM product_variants WHERE id = ?1", [removed])?;
    }
    Ok(())
}

fn write(
    db: &mut Connection,
    id: Option<i64>,
    input: &ProductInput,
    now: &str,
) -> WriteResult<Product> {
    let name = required_text(&input.name, "Tên hàng", 200)?;
    let category = optional_text(input.category.as_deref(), "Nhóm hàng", 80)?;
    let physical_code = optional_text(input.barcode.as_deref(), "Mã vạch", 64)?;
    let sku = optional_text(input.sku.as_deref(), "Mã hàng", 64)?;
    if input.stock_qty < 0 {
        return Err(invalid("Tồn kho không được âm"));
    }
    let units = units(input)?;
    let base = units.iter().find(|unit| unit.base).ok_or(Error::Database)?;
    let variants = input.variants.as_deref().map(variants).transpose()?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = if let Some(id) = id {
        Some(
            tx.query_row(
                "SELECT barcode, has_physical_barcode FROM products WHERE id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?
            .ok_or(Error::Missing)?,
        )
    } else {
        None
    };
    let barcode = match (physical_code, old) {
        (Some(code), _) => code.to_owned(),
        (None, Some((code, false))) => code,
        (None, _) => next_barcode(&tx)?,
    };
    let sku = sku.unwrap_or(&barcode);
    let codes = catalog_barcodes(&tx, &barcode, sku, input.extra_barcodes.as_deref(), id)?;
    if physical_code.is_none()
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM products WHERE has_physical_barcode = 0
                       AND trim(name) = ?1 COLLATE NOCASE AND id IS NOT ?2)",
            params![name, id],
            |row| row.get(0),
        )?
    {
        return Err(invalid("Đã có hàng không mã vạch trùng tên"));
    }
    let real = codes.iter().any(|&(code, _)| is_valid_gtin(Some(code)));
    let active = input.active.unwrap_or(true);
    let physical = physical_code.is_some();
    let id = if let Some(id) = id {
        tx.execute(
            "UPDATE products SET barcode = ?1, sku = ?2, name = ?3, category = ?4,
               cost_price = ?5, sell_price = ?6, stock_qty = ?7, unit = ?8, active = ?9,
               real_barcode = ?10, has_physical_barcode = ?11, updated_at = ?12 WHERE id = ?13",
            params![
                barcode,
                sku,
                name,
                category,
                base.cost_price,
                base.sell_price,
                input.stock_qty,
                base.name,
                active,
                real,
                physical,
                now,
                id
            ],
        )?;
        tx.execute("DELETE FROM product_units WHERE product_id = ?1", [id])?;
        tx.execute("DELETE FROM product_barcodes WHERE product_id = ?1", [id])?;
        id
    } else {
        tx.execute(
            "INSERT INTO products (barcode, sku, name, category, cost_price, sell_price,
               stock_qty, unit, active, real_barcode, has_physical_barcode, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
            params![
                barcode,
                sku,
                name,
                category,
                base.cost_price,
                base.sell_price,
                input.stock_qty,
                base.name,
                active,
                real,
                physical,
                now
            ],
        )?;
        tx.last_insert_rowid()
    };
    for (order, unit) in units.iter().enumerate() {
        tx.execute(
            "INSERT INTO product_units (product_id, name, factor, sell_price, cost_price, is_base, sort_order)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, unit.name, unit.factor, unit.sell_price, unit.cost_price, unit.base, order],
        )?;
    }
    for (code, kind) in codes {
        tx.execute(
            "INSERT INTO product_barcodes (product_id, code, kind) VALUES (?1, ?2, ?3)",
            params![id, code, kind],
        )?;
    }
    sync_variants(&tx, id, variants.as_deref())?;
    let product = product_read::get_in(&tx, id)?.ok_or(Error::Database)?;
    tx.commit()?;
    Ok(product)
}

#[tauri::command]
pub(crate) async fn preview_create_product(
    state: State<'_, PreviewState>,
    token: String,
    input: ProductInput,
) -> Result<ProductView, String> {
    state.with_session(&token, |db| {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        write(db, None, &input, &now)
            .map(ProductView::from)
            .map_err(String::from)
    })
}

#[tauri::command]
pub(crate) async fn preview_quick_product(
    state: State<'_, PreviewState>,
    token: String,
    input: QuickProductInput,
) -> Result<ProductView, String> {
    preview_create_product(state, token, input.into()).await
}

#[tauri::command]
pub(crate) async fn preview_update_product(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
    input: ProductInput,
) -> Result<ProductView, String> {
    state.with_session(&token, |db| {
        let id = id
            .parse::<i64>()
            .map_err(|_| "Mã hàng hóa không hợp lệ".to_string())?;
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        write(db, Some(id), &input, &now)
            .map(ProductView::from)
            .map_err(String::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", true).unwrap();
        crate::migrate(&mut db).unwrap();
        db
    }

    fn input(name: &str) -> ProductInput {
        ProductInput {
            barcode: None,
            sku: None,
            name: name.into(),
            category: None,
            cost_price: "10500.01".into(),
            sell_price: "12000".into(),
            stock_qty: 0,
            unit: None,
            units: None,
            variants: None,
            extra_barcodes: None,
            active: None,
        }
    }

    #[test]
    fn allocates_internal_ean_and_preserves_code_on_update() {
        let mut db = db();
        let mut data = input("Sữa");
        let product = write(&mut db, None, &data, "created").unwrap();
        assert!(!product.has_physical_barcode);
        assert!(product.real_barcode);
        assert_eq!(product.barcode, "2900000000018");
        assert_eq!(product.cost_price, 1050001);
        assert!(matches!(
            write(&mut db, None, &data, "duplicate"),
            Err(Error::Invalid(_))
        ));
        data.name = "Sữa tươi".into();
        let updated = write(&mut db, Some(product.id), &data, "updated").unwrap();
        assert_eq!(updated.barcode, product.barcode);
        assert_eq!(updated.created_at, "created");
        assert_ne!(updated.units[0].id, product.units[0].id);
    }

    #[test]
    fn preserves_variant_identity_and_applies_unit_cost_and_barcode_rules() {
        let mut db = db();
        let mut data = input("Sữa");
        data.barcode = Some("SKU1".into());
        data.extra_barcodes = Some(vec![Some("036000291452".into()), Some("SKU1".into())]);
        data.units = Some(vec![UnitInput {
            name: "Thùng".into(),
            factor: 6,
            sell_price: "12000".into(),
            cost_price: None,
            base: None,
        }]);
        data.variants = Some(vec![VariantInput {
            id: None,
            name: "Đỏ".into(),
            sell_price: Some("12500.00".into()),
            cost_price: None,
        }]);
        let product = write(&mut db, None, &data, "created").unwrap();
        assert_eq!(product.barcodes, ["SKU1", "036000291452"]);
        assert!(product.real_barcode);
        assert_eq!(product.units[0].factor, 1);
        assert_eq!(product.cost_price, 6_300_006);
        let original = product.variants[0].id;
        db.execute(
            "UPDATE product_variants SET image_filename = 'kept.png' WHERE id = ?1",
            [original],
        )
        .unwrap();
        data.variants.as_mut().unwrap()[0].id = Some(original.to_string());
        let updated = write(&mut db, Some(product.id), &data, "updated").unwrap();
        assert_eq!(updated.variants[0].id, original);
        assert!(updated.variants[0].has_image);
        data.variants = Some(vec![]);
        assert!(write(&mut db, Some(product.id), &data, "updated")
            .unwrap()
            .variants
            .is_empty());
    }

    #[test]
    fn failed_update_leaves_original_product_units_and_variants() {
        let mut db = db();
        let mut data = input("Sữa");
        let original = write(&mut db, None, &data, "created").unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_variant BEFORE INSERT ON product_variants
             BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
        )
        .unwrap();
        data.name = "New".into();
        data.variants = Some(vec![VariantInput {
            id: None,
            name: "Đỏ".into(),
            sell_price: None,
            cost_price: None,
        }]);
        assert!(matches!(
            write(&mut db, Some(original.id), &data, "bad"),
            Err(Error::Database)
        ));
        assert_eq!(
            product_read::get(&mut db, original.id).unwrap().unwrap(),
            original
        );
    }

    #[test]
    fn rejects_duplicate_aliases_and_off_step_prices() {
        let mut db = db();
        let mut first = input("First");
        first.barcode = Some("SKU1".into());
        first.extra_barcodes = Some(vec![Some("ALIAS".into())]);
        write(&mut db, None, &first, "created").unwrap();
        let mut second = input("Second");
        second.barcode = Some("alias".into());
        assert!(matches!(
            write(&mut db, None, &second, "duplicate"),
            Err(Error::Invalid(_))
        ));
        second.barcode = Some("SKU2".into());
        second.sell_price = "10500.01".into();
        assert!(matches!(
            write(&mut db, None, &second, "invalid price"),
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            db.query_row("SELECT count(*) FROM products", [], |row| row
                .get::<_, i32>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn quick_create_defaults_to_zero_cost_and_stock_with_internal_ean() {
        let mut db = db();
        let request = ProductInput::from(QuickProductInput {
            name: " Hàng thử ".into(),
            sell_price: "4500".into(),
            cost_price: None,
            unit: Some(" Túi ".into()),
        });
        let product = write(&mut db, None, &request, "created").unwrap();
        assert_eq!(product.name, "Hàng thử");
        assert_eq!(product.cost_price, 0);
        assert_eq!(product.sell_price, 450_000);
        assert_eq!(product.stock_qty, 0);
        assert!(product.active && product.real_barcode && !product.has_physical_barcode);
        assert!(product.barcode.starts_with("29"));
        assert_eq!(product.units.len(), 1);
        assert_eq!(product.units[0].name, "Túi");
        assert!(product.units[0].base);
    }
}
