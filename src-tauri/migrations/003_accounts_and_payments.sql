-- Import existing IDs and hashes. Bootstrap of a new store is a separate operation.
CREATE TABLE users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    pin_hash TEXT,
    created_at TEXT NOT NULL
) STRICT;

CREATE TABLE card_products (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    telco TEXT NOT NULL,
    denomination INTEGER NOT NULL,
    price INTEGER NOT NULL,
    active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL,
    UNIQUE (telco, denomination)
) STRICT;

CREATE TABLE card_orders (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    reference_number TEXT NOT NULL UNIQUE,
    user_id INTEGER NOT NULL REFERENCES users(id),
    product_id INTEGER NOT NULL REFERENCES card_products(id),
    amount INTEGER NOT NULL,
    status TEXT NOT NULL,
    vtc_trans_ref TEXT,
    vtc_message TEXT,
    payment_type TEXT,
    paid_at TEXT,
    delivered_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_card_orders_user ON card_orders(user_id);
CREATE INDEX idx_card_orders_status ON card_orders(status);

CREATE TABLE card_codes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    order_id INTEGER NOT NULL REFERENCES card_orders(id) ON DELETE CASCADE,
    serial_enc TEXT NOT NULL,
    code_enc TEXT NOT NULL,
    delivered_at TEXT NOT NULL
) STRICT;
CREATE INDEX idx_card_codes_order ON card_codes(order_id);

CREATE TABLE shop_qr_config (
    id INTEGER PRIMARY KEY,
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    bank_bin TEXT NOT NULL DEFAULT '',
    account_no TEXT NOT NULL DEFAULT '',
    account_name TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
) STRICT;

CREATE TABLE debt_qr_payments (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    customer_id INTEGER NOT NULL REFERENCES customers(id),
    amount INTEGER NOT NULL,
    code TEXT NOT NULL UNIQUE,
    transfer_content TEXT NOT NULL,
    qr_image_url TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    used_at TEXT
) STRICT;
CREATE INDEX idx_debt_qr_customer_status ON debt_qr_payments(customer_id, status);

CREATE TABLE shop_settings (
    setting_key TEXT NOT NULL PRIMARY KEY,
    setting_value TEXT NOT NULL
) STRICT;
