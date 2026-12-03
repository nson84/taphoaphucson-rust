-- Core tables for an isolated migration fixture. Monetary integers are hundredths of VND.
CREATE TABLE customers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    note TEXT,
    parent_name TEXT,
    trashed_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_customers_name ON customers(name);
CREATE INDEX idx_customers_trashed_at ON customers(trashed_at);

CREATE TABLE products (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    barcode TEXT NOT NULL UNIQUE,
    sku TEXT UNIQUE,
    name TEXT NOT NULL,
    category TEXT,
    cost_price INTEGER NOT NULL,
    sell_price INTEGER NOT NULL,
    stock_qty INTEGER NOT NULL DEFAULT 0,
    unit TEXT,
    active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    real_barcode INTEGER CHECK (real_barcode IN (0, 1)),
    image_filename TEXT,
    has_physical_barcode INTEGER NOT NULL DEFAULT 1 CHECK (has_physical_barcode IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_products_name ON products(name);
CREATE INDEX idx_products_active ON products(active);
CREATE INDEX idx_products_real_barcode ON products(real_barcode);

CREATE TABLE sales (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    code TEXT NOT NULL UNIQUE,
    client_request_id TEXT UNIQUE,
    customer_id INTEGER REFERENCES customers(id) ON DELETE SET NULL,
    payment_method TEXT NOT NULL,
    total_amount INTEGER NOT NULL,
    discount_amount INTEGER NOT NULL DEFAULT 0,
    paid_amount INTEGER NOT NULL,
    debt_amount INTEGER NOT NULL DEFAULT 0,
    cost_total INTEGER NOT NULL DEFAULT 0,
    rounding_amount INTEGER NOT NULL DEFAULT 0,
    note TEXT,
    occurred_at TEXT NOT NULL,
    cancelled_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_sales_occurred_at ON sales(occurred_at);
CREATE INDEX idx_sales_customer ON sales(customer_id);

CREATE TABLE sale_items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sale_id INTEGER NOT NULL REFERENCES sales(id) ON DELETE CASCADE,
    product_id INTEGER REFERENCES products(id) ON DELETE SET NULL,
    barcode TEXT NOT NULL,
    product_name TEXT NOT NULL,
    variant_name TEXT,
    qty INTEGER NOT NULL,
    unit_price INTEGER NOT NULL,
    cost_price INTEGER NOT NULL,
    line_total INTEGER NOT NULL,
    unit_name TEXT,
    unit_factor INTEGER NOT NULL DEFAULT 1,
    product_unit_id INTEGER,
    stock_deducted INTEGER
) STRICT;
CREATE INDEX idx_sale_items_sale ON sale_items(sale_id);

CREATE TABLE debts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    customer_id INTEGER NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
    sale_id INTEGER REFERENCES sales(id) ON DELETE SET NULL,
    debt_type TEXT NOT NULL DEFAULT 'PERSONAL',
    amount INTEGER NOT NULL,
    product_note TEXT,
    customer_note TEXT,
    picker_name TEXT,
    occurred_at TEXT NOT NULL,
    paid INTEGER NOT NULL DEFAULT 0 CHECK (paid IN (0, 1)),
    paid_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_debts_sale ON debts(sale_id);
CREATE INDEX idx_debts_customer ON debts(customer_id);
CREATE INDEX idx_debts_occurred_at ON debts(occurred_at);
CREATE INDEX idx_debts_paid ON debts(paid);
