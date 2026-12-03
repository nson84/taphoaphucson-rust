const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { DatabaseSync } = require('node:sqlite');

const db = new DatabaseSync(':memory:', { enableForeignKeyConstraints: true });
try {
  db.exec(readFileSync(join(__dirname, '../migrations/001_sales_core.sql'), 'utf8'));
  db.exec(readFileSync(join(__dirname, '../migrations/002_catalog.sql'), 'utf8'));
  db.exec(readFileSync(join(__dirname, '../migrations/003_accounts_and_payments.sql'), 'utf8'));
  db.exec(`
    INSERT INTO customers VALUES (10, 'Khách thử', NULL, NULL, NULL, '2026-11-27', '2026-11-27');
    INSERT INTO products (id, barcode, name, cost_price, sell_price, created_at, updated_at)
    VALUES (20, 'TEST-20', 'Hàng thử', 500000, 1050000, '2026-11-27', '2026-11-27');
    INSERT INTO product_units (product_id, name, sell_price, is_base) VALUES (20, 'Cái', 1050000, 1);
    INSERT INTO product_barcodes (product_id, code) VALUES (20, 'TEST-ALT-20');
    INSERT INTO product_variants (product_id, name) VALUES (20, 'Đỏ');
  `);
  const insertSale = db.prepare(`
    INSERT INTO sales (id, code, client_request_id, customer_id, payment_method,
      total_amount, rounding_amount, paid_amount, occurred_at, created_at, updated_at)
    VALUES (?, ?, ?, 10, 'CASH', 1100000, 50000, 1100000, '2026-11-27', '2026-11-27', '2026-11-27')
  `);
  insertSale.run(30, 'TEST-30', 'request-1');
  assert.throws(() => insertSale.run(31, 'TEST-31', 'request-1'), /UNIQUE constraint failed: sales.client_request_id/);
  const insertItem = db.prepare(`
    INSERT INTO sale_items (sale_id, product_id, barcode, product_name, qty, unit_price,
      cost_price, line_total, stock_deducted)
    VALUES (?, 20, 'TEST-20', 'Hàng thử', 1, 1050000, 500000, 1050000, NULL)
  `);
  assert.throws(() => insertItem.run(999), /FOREIGN KEY constraint failed/);
  insertItem.run(30);
  db.exec('DELETE FROM products WHERE id = 20');
  const item = db.prepare('SELECT * FROM sale_items').get();
  for (const table of ['product_units', 'product_barcodes', 'product_variants']) {
    assert.equal(db.prepare(`SELECT count(*) AS total FROM ${table}`).get().total, 0);
  }
  assert.equal(item.product_id, null);
  assert.equal(item.product_name, 'Hàng thử');
  assert.equal(item.barcode, 'TEST-20');
  assert.equal(item.stock_deducted, null);
  assert.equal(item.line_total, 1050000);
  assert.deepEqual(db.prepare('PRAGMA foreign_key_check').all(), []);
  assert.equal(db.prepare('PRAGMA integrity_check').get().integrity_check, 'ok');
  console.log('SQLite sales schema fixture passed');
} finally {
  db.close();
}
