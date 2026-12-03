use crate::preview_ipc::PreviewState;
use crate::product_read::{self, BarcodeMatch, Product, Unit, Variant};
use serde::{Deserialize, Serialize};
use tauri::State;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProductOptions {
    #[serde(default)]
    query: String,
    #[serde(default)]
    active_only: bool,
    #[serde(default)]
    code_type: String,
    #[serde(default)]
    page: i32,
    #[serde(default = "default_size")]
    size: i32,
}

fn default_size() -> i32 {
    20
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProductPageView {
    content: Vec<ProductView>,
    page: i32,
    size: i32,
    total_elements: i64,
    total_pages: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProductView {
    id: String,
    barcode: String,
    sku: Option<String>,
    name: String,
    category: Option<String>,
    cost_price: String,
    sell_price: String,
    stock_qty: i32,
    unit: Option<String>,
    active: bool,
    real_barcode: bool,
    has_physical_barcode: bool,
    has_image: bool,
    units: Vec<UnitView>,
    variants: Vec<VariantView>,
    barcodes: Vec<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UnitView {
    id: String,
    name: String,
    factor: i32,
    sell_price: String,
    cost_price: String,
    base: bool,
    sort_order: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VariantView {
    id: String,
    name: String,
    has_image: bool,
    sell_price: Option<String>,
    cost_price: Option<String>,
    sort_order: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BarcodeCheckView {
    exists: bool,
    product_id: Option<String>,
    name: Option<String>,
    barcode: Option<String>,
    active: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodeStatsView {
    real: i64,
    fake: i64,
    nobarcode: i64,
    no_cost: i64,
    barcode_name: i64,
    internal_sku: i64,
    total: i64,
}

fn decimal_vnd(amount: i64) -> String {
    let magnitude = amount.unsigned_abs();
    let sign = if amount < 0 { "-" } else { "" };
    format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100)
}

impl From<Product> for ProductView {
    fn from(value: Product) -> Self {
        Self {
            id: value.id.to_string(),
            barcode: value.barcode,
            sku: value.sku,
            name: value.name,
            category: value.category,
            cost_price: decimal_vnd(value.cost_price),
            sell_price: decimal_vnd(value.sell_price),
            stock_qty: value.stock_qty,
            unit: value.unit,
            active: value.active,
            real_barcode: value.real_barcode,
            has_physical_barcode: value.has_physical_barcode,
            has_image: value.has_image,
            units: value.units.into_iter().map(UnitView::from).collect(),
            variants: value.variants.into_iter().map(VariantView::from).collect(),
            barcodes: value.barcodes,
            created_at: value.created_at,
            updated_at: value.updated_at,
        }
    }
}

impl From<Unit> for UnitView {
    fn from(value: Unit) -> Self {
        Self {
            id: value.id.to_string(),
            name: value.name,
            factor: value.factor,
            sell_price: decimal_vnd(value.sell_price),
            cost_price: decimal_vnd(value.cost_price),
            base: value.base,
            sort_order: value.sort_order,
        }
    }
}

impl From<Variant> for VariantView {
    fn from(value: Variant) -> Self {
        Self {
            id: value.id.to_string(),
            name: value.name,
            has_image: value.has_image,
            sell_price: value.sell_price.map(decimal_vnd),
            cost_price: value.cost_price.map(decimal_vnd),
            sort_order: value.sort_order,
        }
    }
}

impl From<Option<BarcodeMatch>> for BarcodeCheckView {
    fn from(value: Option<BarcodeMatch>) -> Self {
        match value {
            Some(value) => Self {
                exists: true,
                product_id: Some(value.id.to_string()),
                name: Some(value.name),
                barcode: Some(value.barcode),
                active: value.active,
            },
            None => Self {
                exists: false,
                product_id: None,
                name: None,
                barcode: None,
                active: false,
            },
        }
    }
}

fn read_error(_: rusqlite::Error) -> String {
    "Không thể đọc dữ liệu hàng hóa".into()
}

fn id_arg(value: &str) -> Result<i64, String> {
    value.parse().map_err(|_| "Mã hàng hóa không hợp lệ".into())
}

fn read_stats(db: &rusqlite::Connection) -> Result<CodeStatsView, String> {
    db.query_row(
        "SELECT count(*) FILTER (WHERE real_barcode = 1),
                count(*) FILTER (WHERE real_barcode = 0),
                count(*) FILTER (WHERE has_physical_barcode = 0),
                count(*) FILTER (WHERE cost_price = 0),
                count(*) FILTER (WHERE length(trim(name)) IN (8, 12, 13, 14)
                                  AND trim(name) NOT GLOB '*[^0-9]*'),
                count(*) FILTER (WHERE real_barcode = 1 AND sku <> barcode COLLATE NOCASE),
                count(*)
         FROM products",
        [],
        |row| {
            Ok(CodeStatsView {
                real: row.get(0)?,
                fake: row.get(1)?,
                nobarcode: row.get(2)?,
                no_cost: row.get(3)?,
                barcode_name: row.get(4)?,
                internal_sku: row.get(5)?,
                total: row.get(6)?,
            })
        },
    )
    .map_err(read_error)
}

#[tauri::command]
pub(crate) async fn preview_products(
    state: State<'_, PreviewState>,
    token: String,
    options: ProductOptions,
) -> Result<ProductPageView, String> {
    state.with_session(&token, |db| {
        if options.page < 0 || options.size <= 0 {
            return Err("Phân trang hàng hóa không hợp lệ".into());
        }
        let result = product_read::search(
            db,
            &options.query,
            options.active_only,
            &options.code_type,
            options.page,
            options.size,
        )
        .map_err(read_error)?;
        let size = i64::from(options.size);
        Ok(ProductPageView {
            content: result.content.into_iter().map(ProductView::from).collect(),
            page: options.page,
            size: options.size,
            total_elements: result.total_elements,
            total_pages: result.total_elements / size
                + i64::from(result.total_elements % size != 0),
        })
    })
}

#[tauri::command]
pub(crate) async fn preview_product(
    state: State<'_, PreviewState>,
    token: String,
    id: String,
) -> Result<ProductView, String> {
    state.with_session(&token, |db| {
        product_read::get(db, id_arg(&id)?)
            .map_err(read_error)?
            .map(ProductView::from)
            .ok_or_else(|| "Không tìm thấy hàng hóa".into())
    })
}

#[tauri::command]
pub(crate) async fn preview_product_by_barcode(
    state: State<'_, PreviewState>,
    token: String,
    barcode: String,
) -> Result<ProductView, String> {
    state.with_session(&token, |db| {
        let barcode = barcode.trim();
        if barcode.is_empty() {
            return Err("Mã vạch không được trống".into());
        }
        product_read::by_barcode(db, barcode)
            .map_err(read_error)?
            .map(ProductView::from)
            .ok_or_else(|| format!("Không tìm thấy hàng hóa với mã: {barcode}"))
    })
}

#[tauri::command]
pub(crate) async fn preview_product_barcode_check(
    state: State<'_, PreviewState>,
    token: String,
    barcode: String,
    exclude_id: Option<String>,
) -> Result<BarcodeCheckView, String> {
    state.with_session(&token, |db| {
        let exclude_id = exclude_id.as_deref().map(id_arg).transpose()?;
        product_read::check_barcode(db, &barcode, exclude_id)
            .map(BarcodeCheckView::from)
            .map_err(read_error)
    })
}

#[tauri::command]
pub(crate) async fn preview_product_code_stats(
    state: State<'_, PreviewState>,
    token: String,
) -> Result<CodeStatsView, String> {
    state.with_session(&token, |db| read_stats(db))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_and_catalog_identifiers_keep_exact_values() {
        let variant = VariantView::from(Variant {
            id: 9_007_199_254_740_993,
            name: "Đỏ".into(),
            has_image: false,
            sell_price: Some(120001),
            cost_price: None,
            sort_order: 1,
        });
        assert_eq!(variant.id, "9007199254740993");
        assert_eq!(variant.sell_price.as_deref(), Some("1200.01"));
        assert!(variant.cost_price.is_none());
        assert_eq!(decimal_vnd(-1), "-0.01");
        assert_eq!(decimal_vnd(i64::MIN), "-92233720368547758.08");
    }

    #[test]
    fn stats_preserve_null_false_and_no_physical_barcode_as_distinct_states() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        crate::migrate(&mut db).unwrap();
        db.execute_batch(
            "INSERT INTO products
                 (barcode, sku, name, cost_price, sell_price, active, real_barcode,
                  has_physical_barcode, created_at, updated_at)
             VALUES ('123', 'SKU', '00123456', 0, 0, 1, 1, 1, 'c', 'u'),
                    ('ABC', NULL, 'Hàng', 1, 0, 0, 0, 0, 'c', 'u'),
                    ('999', NULL, 'Khác', 1, 0, 1, NULL, 1, 'c', 'u');",
        )
        .unwrap();
        let stats = read_stats(&db).unwrap();
        assert_eq!(
            (stats.real, stats.fake, stats.nobarcode, stats.total),
            (1, 1, 1, 3)
        );
        assert_eq!(
            (stats.no_cost, stats.barcode_name, stats.internal_sku),
            (1, 1, 1)
        );
    }
}
