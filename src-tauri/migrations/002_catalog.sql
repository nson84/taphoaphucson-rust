CREATE TABLE product_units (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    product_id INTEGER NOT NULL REFERENCES products(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    factor INTEGER NOT NULL DEFAULT 1,
    sell_price INTEGER NOT NULL,
    cost_price INTEGER NOT NULL DEFAULT 0,
    is_base INTEGER NOT NULL DEFAULT 0 CHECK (is_base IN (0, 1)),
    sort_order INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX idx_product_units_product ON product_units(product_id);

CREATE TABLE product_barcodes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    product_id INTEGER NOT NULL REFERENCES products(id) ON DELETE CASCADE,
    code TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL DEFAULT 'BARCODE'
) STRICT;
CREATE INDEX idx_product_barcodes_product ON product_barcodes(product_id);

CREATE TABLE product_variants (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    product_id INTEGER NOT NULL REFERENCES products(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    image_filename TEXT,
    sell_price INTEGER,
    cost_price INTEGER,
    sort_order INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX idx_product_variants_product ON product_variants(product_id);
