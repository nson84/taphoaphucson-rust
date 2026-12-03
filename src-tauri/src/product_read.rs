use rusqlite::{named_params, params, Connection, OptionalExtension, Result, Row};
use std::collections::BTreeMap;

/// Prices in this repository use integer hundredths of VND.
#[derive(Debug, PartialEq, Eq)]
pub struct Product {
    pub id: i64,
    pub barcode: String,
    pub sku: Option<String>,
    pub name: String,
    pub category: Option<String>,
    pub cost_price: i64,
    pub sell_price: i64,
    pub stock_qty: i32,
    pub unit: Option<String>,
    pub active: bool,
    pub real_barcode: bool,
    pub has_physical_barcode: bool,
    pub has_image: bool,
    pub units: Vec<Unit>,
    pub variants: Vec<Variant>,
    pub barcodes: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Unit {
    pub id: i64,
    pub name: String,
    pub factor: i32,
    pub sell_price: i64,
    pub cost_price: i64,
    pub base: bool,
    pub sort_order: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Variant {
    pub id: i64,
    pub name: String,
    pub has_image: bool,
    pub sell_price: Option<i64>,
    pub cost_price: Option<i64>,
    pub sort_order: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ProductPage {
    pub content: Vec<Product>,
    pub total_elements: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BarcodeMatch {
    pub id: i64,
    pub name: String,
    pub barcode: String,
    pub active: bool,
}

const BASE_QUERY: &str = "SELECT p.* FROM products p";
const FILTERS: &str = "
    WHERE (NOT :active_only OR p.active = 1)
      AND (:code_type = 'all'
           OR (:code_type = 'fake' AND p.real_barcode = 0)
           OR (:code_type = 'real' AND p.real_barcode = 1)
           OR (:code_type = 'nobarcode' AND p.has_physical_barcode = 0)
           OR (:code_type = 'nocost' AND p.cost_price = 0)
           OR (:code_type = 'barname' AND length(trim(p.name)) IN (8, 12, 13, 14)
               AND trim(p.name) NOT GLOB '*[^0-9]*'))
      AND (:q = '' OR p.name LIKE '%' || :q || '%'
           OR p.barcode LIKE '%' || :q || '%' OR p.sku LIKE '%' || :q || '%'
           OR p.category LIKE '%' || :q || '%'
           OR EXISTS (SELECT 1 FROM product_barcodes b WHERE b.product_id = p.id
                      AND b.code LIKE '%' || :q || '%'))";
const ORDER: &str = "
    ORDER BY CASE
        WHEN :q = '' THEN 9
        WHEN p.barcode = :q COLLATE NOCASE OR p.sku = :q COLLATE NOCASE THEN 0
        WHEN p.barcode LIKE :q || '%' OR p.sku LIKE :q || '%' THEN 1
        WHEN EXISTS (SELECT 1 FROM product_barcodes b WHERE b.product_id = p.id
                     AND b.code LIKE :q || '%') THEN 2
        WHEN p.barcode LIKE '%' || :q || '%' THEN 3
        WHEN p.name LIKE :q || '%' THEN 4
        ELSE 5
    END, p.name COLLATE NOCASE, p.id
    LIMIT :limit OFFSET :offset";

// An alias takes precedence over a legacy primary code, including if the
// alias belongs to an inactive product. Do not turn a barcode miss into SKU search.
const BARCODE_ID: &str = "
    COALESCE((SELECT product_id FROM product_barcodes WHERE code = ?1),
             (SELECT product_id FROM product_barcodes WHERE code = ?1 COLLATE NOCASE ORDER BY id LIMIT 1),
             (SELECT id FROM products WHERE barcode = ?1),
             (SELECT id FROM products WHERE barcode = ?1 COLLATE NOCASE ORDER BY id LIMIT 1))";

fn has_image(path: Option<String>) -> bool {
    path.is_some_and(|path| !path.trim().is_empty())
}

fn read_product(row: &Row<'_>) -> Result<Product> {
    Ok(Product {
        id: row.get("id")?,
        barcode: row.get("barcode")?,
        sku: row.get("sku")?,
        name: row.get("name")?,
        category: row.get("category")?,
        cost_price: row.get("cost_price")?,
        sell_price: row.get("sell_price")?,
        stock_qty: row.get("stock_qty")?,
        unit: row.get("unit")?,
        active: row.get("active")?,
        real_barcode: row.get::<_, Option<bool>>("real_barcode")?.unwrap_or(false),
        has_physical_barcode: row.get("has_physical_barcode")?,
        has_image: has_image(row.get("image_filename")?),
        units: vec![],
        variants: vec![],
        barcodes: vec![],
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn load_catalog_children(db: &Connection, products: &mut [Product]) -> Result<()> {
    if products.is_empty() {
        return Ok(());
    }
    let mut by_id: BTreeMap<_, _> = products
        .iter_mut()
        .map(|product| (product.id, product))
        .collect();
    let ids = format!(
        "[{}]",
        by_id
            .keys()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut unit_stmt = db.prepare_cached(
        "SELECT product_id, id, name, factor, sell_price, cost_price, is_base, sort_order
         FROM product_units WHERE product_id IN (SELECT value FROM json_each(?1))
         ORDER BY product_id, sort_order, id",
    )?;
    let mut units = unit_stmt.query([&ids])?;
    while let Some(row) = units.next()? {
        let product = by_id
            .get_mut(&row.get::<_, i64>(0)?)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        product.units.push(Unit {
            id: row.get(1)?,
            name: row.get(2)?,
            factor: row.get(3)?,
            sell_price: row.get(4)?,
            cost_price: row.get(5)?,
            base: row.get(6)?,
            sort_order: row.get(7)?,
        });
    }
    let mut variant_stmt = db.prepare_cached(
        "SELECT product_id, id, name, image_filename, sell_price, cost_price, sort_order
         FROM product_variants WHERE product_id IN (SELECT value FROM json_each(?1))
         ORDER BY product_id, sort_order, id",
    )?;
    let mut variants = variant_stmt.query([&ids])?;
    while let Some(row) = variants.next()? {
        let product = by_id
            .get_mut(&row.get::<_, i64>(0)?)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        product.variants.push(Variant {
            id: row.get(1)?,
            name: row.get(2)?,
            has_image: has_image(row.get(3)?),
            sell_price: row.get(4)?,
            cost_price: row.get(5)?,
            sort_order: row.get(6)?,
        });
    }
    let mut barcode_stmt = db.prepare_cached(
        "SELECT product_id, code FROM product_barcodes
         WHERE product_id IN (SELECT value FROM json_each(?1))
         ORDER BY product_id, id",
    )?;
    let mut barcodes = barcode_stmt.query([&ids])?;
    while let Some(row) = barcodes.next()? {
        let product = by_id
            .get_mut(&row.get::<_, i64>(0)?)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        product.barcodes.push(row.get(1)?);
    }
    Ok(())
}

fn get_with(
    db: &mut Connection,
    sql: &str,
    args: impl rusqlite::Params,
) -> Result<Option<Product>> {
    let tx = db.transaction()?;
    let mut product = tx.query_row(sql, args, read_product).optional()?;
    load_catalog_children(&tx, product.as_mut_slice())?;
    tx.commit()?;
    Ok(product)
}

pub fn get(db: &mut Connection, id: i64) -> Result<Option<Product>> {
    let tx = db.transaction()?;
    let product = get_in(&tx, id)?;
    tx.commit()?;
    Ok(product)
}

pub(crate) fn get_in(db: &Connection, id: i64) -> Result<Option<Product>> {
    let mut product = db
        .query_row(&format!("{BASE_QUERY} WHERE p.id = ?1"), [id], read_product)
        .optional()?;
    load_catalog_children(db, product.as_mut_slice())?;
    Ok(product)
}

pub fn by_barcode(db: &mut Connection, barcode: &str) -> Result<Option<Product>> {
    let barcode = barcode.trim();
    if barcode.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    get_with(
        db,
        &format!("{BASE_QUERY} WHERE p.id = {BARCODE_ID} AND p.active = 1"),
        [barcode],
    )
}

pub fn check_barcode(
    db: &Connection,
    barcode: &str,
    exclude_id: Option<i64>,
) -> Result<Option<BarcodeMatch>> {
    let barcode = barcode.trim();
    if barcode.is_empty() {
        return Ok(None);
    }
    db.query_row(
        &format!("SELECT id, name, barcode, active FROM products WHERE id = {BARCODE_ID} AND id IS NOT ?2"),
        params![barcode, exclude_id],
        |row| Ok(BarcodeMatch {
            id: row.get(0)?, name: row.get(1)?, barcode: row.get(2)?, active: row.get(3)?,
        }),
    ).optional()
}

/// SQLite's default LIKE collation handles ASCII case only. Vietnamese/MySQL
/// collation parity still needs a separate decision before using this in IPC.
pub fn search(
    db: &mut Connection,
    query: &str,
    active_only: bool,
    code_type: &str,
    page: i32,
    size: i32,
) -> Result<ProductPage> {
    if page < 0 || size <= 0 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mode = code_type.trim().to_ascii_lowercase();
    let mode = match mode.as_str() {
        "fake" | "real" | "nobarcode" | "nocost" | "barname" => mode.as_str(),
        _ => "all",
    };
    let q = query.trim();
    let offset = i64::from(page) * i64::from(size);
    let tx = db.transaction()?;
    let total_elements = tx.query_row(
        &format!("SELECT count(*) FROM products p {FILTERS}"),
        named_params! { ":q": q, ":active_only": active_only, ":code_type": mode },
        |row| row.get(0),
    )?;
    let mut content = {
        let mut statement = tx.prepare_cached(&format!("{BASE_QUERY} {FILTERS} {ORDER}"))?;
        let rows = statement.query_map(
            named_params! {
                ":q": q, ":active_only": active_only, ":code_type": mode, ":limit": size, ":offset": offset,
            },
            read_product,
        )?;
        rows.collect::<Result<Vec<_>>>()?
    };
    load_catalog_children(&tx, &mut content)?;
    tx.commit()?;
    Ok(ProductPage {
        content,
        total_elements,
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
            "INSERT INTO products
                 (id, barcode, sku, name, category, active, real_barcode, has_physical_barcode,
                  cost_price, sell_price, image_filename, created_at, updated_at)
             VALUES
                 (1, 'XYZ', 'SKU-1', 'Sữa', 'Đồ uống', 1, 1, 1, 100001, 150000, 'x.png', 'c', 'u'),
                 (2, 'XYZ-2', NULL, 'Bánh', NULL, 1, 0, 0, 0, 200000, NULL, 'c', 'u'),
                 (3, 'ABC', NULL, 'XYZ shop', NULL, 0, NULL, 1, 100000, 200000, NULL, 'c', 'u'),
                 (4, 'OLD', NULL, '00123456', NULL, 1, 0, 1, 100000, 200000, ' ', 'c', 'u');
             INSERT INTO product_barcodes (product_id, code) VALUES (1, 'ALIAS'), (3, 'OLD');
             INSERT INTO product_units (id, product_id, name, factor, sell_price, cost_price, is_base, sort_order)
             VALUES (2, 1, 'Lốc', 6, 900000, 600006, 0, 2), (3, 1, 'Hộp', 1, 150000, 100001, 1, 0);
             INSERT INTO product_variants (product_id, name, image_filename, sell_price, sort_order)
             VALUES (1, 'Dâu', 'dau.png', 250000, 1), (1, 'Cam', NULL, NULL, 2);",
        ).unwrap();
        db
    }

    #[test]
    fn lookup_keeps_units_variants_and_exact_price() {
        let mut db = fixture();
        assert_eq!(by_barcode(&mut db, " xyz ").unwrap().unwrap().id, 1);
        let product = by_barcode(&mut db, "alias").unwrap().unwrap();
        assert_eq!(product.id, 1);
        assert_eq!(product.cost_price, 100001);
        assert!(product.has_image);
        assert_eq!(product.barcodes, ["ALIAS"]);
        assert!(product.units[0].base);
        assert_eq!(product.units[1].factor, 6);
        assert_eq!(product.variants[0].sell_price, Some(250000));
        assert!(product.variants[0].has_image);
        assert_eq!(product.variants[1].sell_price, None);
        assert!(!get(&mut db, 4).unwrap().unwrap().has_image);
    }

    #[test]
    fn inactive_alias_masks_primary_but_remains_visible_to_conflict_check() {
        let mut db = fixture();
        assert!(by_barcode(&mut db, "old").unwrap().is_none());
        let found = check_barcode(&db, "old", None).unwrap().unwrap();
        assert_eq!(found.id, 3);
        assert!(!found.active);
        assert!(check_barcode(&db, "old", Some(3)).unwrap().is_none());
        assert!(by_barcode(&mut db, "SKU-1").unwrap().is_none());
    }

    #[test]
    fn searches_exact_barcode_then_prefix_and_filters_catalog() {
        let mut db = fixture();
        let first = search(&mut db, "xyz", false, "all", 0, 2).unwrap();
        assert_eq!(first.total_elements, 3);
        assert_eq!(
            first.content.iter().map(|p| p.id).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(
            search(&mut db, "xyz", false, "all", 1, 2).unwrap().content[0].id,
            3
        );
        assert_eq!(
            search(&mut db, "xyz", true, "all", 1, 2)
                .unwrap()
                .total_elements,
            2
        );
        assert_eq!(
            search(&mut db, "", false, "fake", 0, 20)
                .unwrap()
                .total_elements,
            2
        );
        assert_eq!(
            search(&mut db, "", false, "barname", 0, 20)
                .unwrap()
                .content[0]
                .id,
            4
        );
        assert_eq!(
            search(&mut db, "", false, "nocost", 0, 20).unwrap().content[0].id,
            2
        );
        assert_eq!(
            search(&mut db, "alias", true, "all", 0, 20)
                .unwrap()
                .content[0]
                .id,
            1
        );
    }
}
