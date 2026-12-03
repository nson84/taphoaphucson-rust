const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { readFileSync, readdirSync } = require('node:fs');
const { join } = require('node:path');
const { DatabaseSync } = require('node:sqlite');

const migrationDir = join(__dirname, '../migrations');
const moneyColumns = {
  card_orders: ['amount'],
  card_products: ['price'],
  debt_qr_payments: ['amount'],
  debts: ['amount'],
  product_units: ['cost_price', 'sell_price'],
  product_variants: ['cost_price', 'sell_price'],
  products: ['cost_price', 'sell_price'],
  sale_items: ['cost_price', 'line_total', 'unit_price'],
  sales: ['cost_total', 'debt_amount', 'discount_amount', 'paid_amount', 'rounding_amount', 'total_amount'],
};

class VerificationError extends Error {}

function requireCheck(condition, message) {
  if (!condition) throw new VerificationError(message);
}

function schema(db) {
  const tables = db.prepare(
    "SELECT name FROM sqlite_schema WHERE type = 'table' AND substr(name, 1, 7) != 'sqlite_' ORDER BY name",
  ).all().map(({ name }) => name);
  const columns = db.prepare('SELECT name, type, "notnull", pk FROM pragma_table_info(?) ORDER BY cid');
  return Object.fromEntries(tables.map((table) => [table, columns.all(table)]));
}

function reference() {
  const migrations = readdirSync(migrationDir).filter((file) => /^\d+_.*\.sql$/.test(file)).sort();
  const db = new DatabaseSync(':memory:', { enableForeignKeyConstraints: true });
  try {
    for (const file of migrations) db.exec(readFileSync(join(migrationDir, file), 'utf8'));
    db.exec(`PRAGMA user_version = ${migrations.length}`);
    return db;
  } catch (error) {
    db.close();
    throw error;
  }
}

function quoted(name) {
  return '"' + name.replaceAll('"', '""') + '"';
}

function rowHash(columns, rows) {
  const hash = createHash('sha256');
  for (const row of rows) {
    const values = columns.map(({ name }) => {
      const value = row[name];
      return typeof value === 'bigint' ? value.toString() : value;
    });
    hash.update(JSON.stringify(values) + '\n');
  }
  return hash.digest('hex');
}

function primaryKey(columns) {
  const keys = columns.filter(({ pk }) => pk !== 0);
  requireCheck(keys.length === 1, 'Expected a single primary key per fixture table');
  return keys[0];
}

function compareSnapshot(actual, snapshot, baseline) {
  for (const [table, columns] of Object.entries(schema(baseline))) {
    const key = primaryKey(columns);
    const rows = [...snapshot.tables[table]].sort((left, right) => {
      if (key.type === 'TEXT') {
        return Buffer.compare(Buffer.from(left[key.name]), Buffer.from(right[key.name]));
      }
      const a = BigInt(left[key.name]);
      const b = BigInt(right[key.name]);
      return a < b ? -1 : Number(a > b);
    });
    requireCheck(actual.tables[table].sha256 === rowHash(columns, rows), `Row content mismatch: ${table}`);
  }
}

function report(db, baseline) {
  // Keep the checks and aggregates inside one snapshot.
  db.exec('BEGIN DEFERRED');
  try {
    const expectedVersion = baseline.prepare('PRAGMA user_version').get().user_version;
    requireCheck(db.prepare('PRAGMA user_version').get().user_version === expectedVersion, 'Schema version mismatch');
    requireCheck(
      JSON.stringify(schema(db)) === JSON.stringify(schema(baseline)),
      'Table or column definitions differ from current migrations',
    );
    const integrity = db.prepare('PRAGMA integrity_check(1)').get();
    requireCheck(integrity?.integrity_check === 'ok', 'SQLite integrity check failed');
    requireCheck(db.prepare('PRAGMA foreign_key_check').get() === undefined, 'SQLite foreign key check failed');

    const tables = {};
    for (const [table, columns] of Object.entries(schema(baseline))) {
      const key = primaryKey(columns);
      const rows = db.prepare(`SELECT * FROM ${quoted(table)} ORDER BY ${quoted(key.name)} COLLATE BINARY`);
      rows.setReadBigInts(true);
      const count = db.prepare(`SELECT count(*) AS count FROM ${quoted(table)}`);
      count.setReadBigInts(true);
      const totals = Object.fromEntries((moneyColumns[table] || []).map((name) => [name, 0n]));
      if (Object.keys(totals).length > 0) {
        const values = db.prepare(`SELECT ${Object.keys(totals).map(quoted).join(', ')} FROM ${quoted(table)}`);
        values.setReadBigInts(true);
        for (const row of values.iterate()) {
          for (const [name, value] of Object.entries(row)) {
            if (value === null) continue;
            requireCheck(typeof value === 'bigint', `Unexpected monetary storage in ${table}.${name}`);
            totals[name] += value;
          }
        }
      }
      tables[table] = {
        count: count.get().count.toString(),
        sha256: rowHash(columns, rows.iterate()),
        totals: Object.fromEntries(Object.entries(totals).map(([name, value]) => [name, value.toString()])),
      };
    }
    return { schemaVersion: expectedVersion, moneyUnit: 'VND/100', tables };
  } finally {
    db.exec('ROLLBACK');
  }
}

function compare(actual, expected) {
  // Never include either manifest's values in mismatch output.
  requireCheck(expected?.schemaVersion === actual.schemaVersion && expected.moneyUnit === actual.moneyUnit,
    'Expected manifest version or monetary unit mismatch');
  requireCheck(expected.tables && Object.keys(expected.tables).length === Object.keys(actual.tables).length,
    'Expected manifest table coverage mismatch');
  for (const [table, actualTable] of Object.entries(actual.tables)) {
    const expectedTable = expected.tables[table];
    requireCheck(expectedTable?.count === actualTable.count, `Row count mismatch: ${table}`);
    requireCheck(expectedTable.totals && Object.keys(expectedTable.totals).length === Object.keys(actualTable.totals).length,
      `Expected manifest monetary column coverage mismatch: ${table}`);
    for (const [name, value] of Object.entries(actualTable.totals)) {
      requireCheck(expectedTable.totals[name] === value, `Monetary total mismatch: ${table}.${name}`);
    }
    requireCheck(expectedTable.sha256 === actualTable.sha256, `Row content mismatch: ${table}`);
  }
}

function selfTest() {
  const db = reference();
  const baseline = reference();
  try {
    const insert = db.prepare(
      "INSERT INTO card_products(telco, denomination, price, created_at) VALUES ('TEST', ?, ?, '2026-01-01')",
    );
    insert.run(1, 9_000_000_000_000_000_000n);
    insert.run(2, 9_000_000_000_000_000_001n);
    const actual = report(db, baseline);
    assert.equal(actual.tables.card_products.count, '2');
    assert.equal(actual.tables.card_products.totals.price, '18000000000000000001');
    compare(actual, JSON.parse(JSON.stringify(actual)));
    assert.throws(() => compare(actual, report(baseline, baseline)), /Row count mismatch/);
    const wrongTotal = JSON.parse(JSON.stringify(actual));
    wrongTotal.tables.card_products.totals.price = '18000000000000000000';
    assert.throws(() => compare(actual, wrongTotal), /Monetary total mismatch/);
    db.exec('UPDATE card_products SET price = CASE WHEN denomination = 1 THEN price + 1 ELSE price - 1 END');
    assert.throws(() => compare(report(db, baseline), actual), /Row content mismatch: card_products/);
    db.exec("PRAGMA foreign_keys = OFF; INSERT INTO product_barcodes(product_id, code) VALUES (1, 'TEST')");
    assert.throws(() => report(db, baseline), /foreign key check failed/);
    db.exec('PRAGMA user_version = 0');
    assert.throws(() => report(db, baseline), /Schema version mismatch/);
    console.log('Staged SQLite verifier self-test passed');
  } finally {
    db.close();
    baseline.close();
  }
}

// With no expected manifest, output only the aggregate report. With one,
// print a match result and keep all expected and observed values off stdout.
module.exports = { reference, report, compare, compareSnapshot };

if (require.main === module) try {
  const [database, expectedFile, ...extra] = process.argv.slice(2);
  requireCheck(database && extra.length === 0,
    'Usage: node verify-staged.cjs <staged.sqlite3> [expected.json] | --self-test');
  if (database === '--self-test' && !expectedFile) {
    selfTest();
  } else {
    const baseline = reference();
    try {
      const db = new DatabaseSync(database, { readOnly: true });
      try {
        const actual = report(db, baseline);
        if (expectedFile) {
          compare(actual, JSON.parse(readFileSync(expectedFile, 'utf8')));
          console.log('Staged SQLite aggregate manifest matches');
        } else {
          console.log(JSON.stringify(actual, null, 2));
        }
      } finally {
        db.close();
      }
    } finally {
      baseline.close();
    }
  }
} catch (error) {
  console.error(error instanceof VerificationError ? error.message : 'Could not verify the staged database or expected manifest');
  process.exitCode = 1;
}
