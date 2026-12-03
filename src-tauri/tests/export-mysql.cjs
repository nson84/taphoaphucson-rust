const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const { readFileSync, readdirSync, writeFileSync } = require('node:fs');
const { join } = require('node:path');
const { DatabaseSync } = require('node:sqlite');

// Read-only fixture exporter. Configure a local mysql_config_editor login path
// for a SELECT-only account on taphoa_migration_fixture[_suffix]. Use synthetic
// rows and hashes; stop all writes during export because the auto-increment
// counters are metadata outside the InnoDB snapshot. The JSON is unencrypted.
// Image references are exported. Import requires the matching fixture image directory.
// This contract does not cover production credentials or production DBs.
const MIGRATION_DIR = join(__dirname, '../migrations');
const FIXTURE_SCHEMA = /^taphoa_migration_fixture(?:_[a-z0-9]{1,20})?$/;
const MAX_FIXTURE_BYTES = 16 * 1024 * 1024;
const MONEY_FIELDS = new Set([
  'card_orders.amount', 'card_products.price', 'debt_qr_payments.amount', 'debts.amount',
  'product_units.cost_price', 'product_units.sell_price', 'product_variants.cost_price', 'product_variants.sell_price',
  'products.cost_price', 'products.sell_price', 'sale_items.cost_price', 'sale_items.line_total', 'sale_items.unit_price',
  'sales.cost_total', 'sales.debt_amount', 'sales.discount_amount', 'sales.paid_amount', 'sales.rounding_amount',
  'sales.total_amount',
]);

class ExportError extends Error {}

function requireExport(condition, message) {
  if (!condition) throw new ExportError(message);
}

function contract() {
  const migrations = readdirSync(MIGRATION_DIR).filter((name) => /^\d+_.*\.sql$/.test(name)).sort();
  const db = new DatabaseSync(':memory:');
  try {
    for (const name of migrations) db.exec(readFileSync(join(MIGRATION_DIR, name), 'utf8'));
    const names = db.prepare(
      "SELECT name FROM sqlite_schema WHERE type = 'table' AND substr(name, 1, 7) != 'sqlite_' ORDER BY name",
    ).all();
    const columns = db.prepare('SELECT name, type, "notnull", pk FROM pragma_table_info(?) ORDER BY cid');
    return {
      version: migrations.length,
      sequenceTables: db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND sql LIKE '%AUTOINCREMENT%'")
        .all().map(({ name }) => name),
      tables: Object.fromEntries(names.map(({ name }) => [name, columns.all(name)])),
    };
  } finally {
    db.close();
  }
}

function identifier(name) {
  requireExport(/^[a-z_][a-z0-9_]*$/.test(name), 'Unexpected schema identifier');
  return '`' + name + '`';
}

function jsonValue(table, name) {
  const field = identifier(name);
  // Multiplication and cast stay inside MySQL's exact decimal arithmetic.
  if (MONEY_FIELDS.has(`${table}.${name}`)) {
    return `CAST(CAST(${field} * 100 AS DECIMAL(65,0)) AS CHAR)`;
  }
  return `CAST(${field} AS CHAR)`;
}

function snapshotSql({ tables }) {
  const statements = [
    "SET SESSION time_zone = '+07:00'",
    'SET SESSION information_schema_stats_expiry = 0',
    'SET TRANSACTION ISOLATION LEVEL REPEATABLE READ',
    'START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY',
    `SELECT JSON_ARRAY('column', TABLE_NAME, COLUMN_NAME, DATA_TYPE, NUMERIC_PRECISION, NUMERIC_SCALE, IS_NULLABLE)
      FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME != 'flyway_schema_history'`,
  ];
  for (const [table, columns] of Object.entries(tables)) {
    const props = columns.map(({ name }) => `'${name}', ${jsonValue(table, name)}`);
    const ordering = columns.filter(({ pk }) => pk).sort((a, b) => a.pk - b.pk).map(({ name }) => identifier(name));
    requireExport(ordering.length > 0, 'Fixture table lacks a primary key');
    statements.push(
      `SELECT JSON_ARRAY('row', '${table}', JSON_OBJECT(${props.join(', ')})) FROM ${identifier(table)}
        ORDER BY ${ordering.join(', ')}`,
    );
  }
  // Reading each table also opens it, so InnoDB has initialized its counter
  // after a server restart before information_schema is queried.
  statements.push(`SELECT JSON_ARRAY('table', TABLE_NAME, ENGINE, CAST(AUTO_INCREMENT AS CHAR))
    FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME != 'flyway_schema_history'`);
  statements.push('COMMIT');
  return statements.join(';\n') + ';\n';
}

function compatibleColumn(table, { name, type, notnull, pk }, metadata) {
  if (!metadata) return false;
  const [mysqlType, precision, scale, nullable] = metadata;
  if ((nullable === 'NO') !== Boolean(notnull || pk)) return false;
  if (MONEY_FIELDS.has(`${table}.${name}`)) return mysqlType === 'decimal' && precision === 15 && scale === 2;
  if (type === 'INTEGER') return ['bigint', 'int', 'tinyint'].includes(mysqlType);
  return type === 'TEXT' && ['varchar', 'text', 'datetime', 'timestamp'].includes(mysqlType);
}

function toSnapshot(text, { version, tables, sequenceTables }) {
  const actualTables = new Map();
  const actualColumns = new Map();
  const rows = Object.fromEntries(Object.keys(tables).map((table) => [table, []]));
  for (const line of text.split(/\r?\n/)) {
    if (!line) continue;
    const [kind, table, key, ...values] = JSON.parse(line);
    requireExport(Object.hasOwn(tables, table), 'Unexpected business table in MySQL fixture');
    if (kind === 'table') {
      requireExport(key === 'InnoDB' && !actualTables.has(table), `Expected InnoDB table: ${table}`);
      const [nextId] = values;
      requireExport(sequenceTables.includes(table) ? typeof nextId === 'string' && /^[1-9]\d{0,18}$/.test(nextId)
        : nextId === null, `Invalid MySQL auto-increment metadata: ${table}`);
      actualTables.set(table, nextId);
    } else if (kind === 'column') {
      const fullName = `${table}.${key}`;
      requireExport(!actualColumns.has(fullName), 'Duplicate column metadata');
      actualColumns.set(fullName, values);
    } else if (kind === 'row') {
      requireExport(key && typeof key === 'object' && Object.keys(key).length === tables[table].length,
        `Incomplete MySQL fixture row: ${table}`);
      for (const { name, type, notnull, pk } of tables[table]) {
        const value = key[name];
        requireExport(Object.hasOwn(key, name) && (
          value === null ? !notnull && !pk
            : typeof value === 'string' && (type !== 'INTEGER' || /^(?:0|-?[1-9]\d{0,18})$/.test(value))
        ), `Invalid MySQL fixture value: ${table}.${name}`);
      }
      rows[table].push(key);
    } else {
      throw new ExportError('Unknown mysql fixture output');
    }
  }
  requireExport(actualTables.size === Object.keys(tables).length, 'Missing MySQL fixture tables');
  for (const [table, cols] of Object.entries(tables)) {
    for (const column of cols) {
      const field = `${table}.${column.name}`;
      requireExport(compatibleColumn(table, column, actualColumns.get(field)), `Incompatible MySQL fixture column: ${field}`);
      actualColumns.delete(field);
    }
  }
  requireExport(actualColumns.size === 0, 'Unexpected MySQL fixture columns');
  return {
    format: 'phuc-son-synthetic-snapshot-v2', schemaVersion: version, moneyUnit: 'VND/100', tables: rows,
    nextIds: Object.fromEntries(sequenceTables.map((table) => [table, actualTables.get(table)])),
  };
}

function selfTest() {
  const schema = contract();
  const sql = snapshotSql(schema);
  assert.match(sql, /START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY/);
  assert.match(sql, /CAST\(CAST\(`total_amount` \* 100 AS DECIMAL\(65,0\)\) AS CHAR\)/);
  assert.doesNotMatch(sql, /\b(?:INSERT INTO|UPDATE|DELETE FROM|DROP TABLE)\b/i);
  const envelopes = Object.entries(schema.tables).flatMap(([table, cols]) => [
    ['table', table, 'InnoDB', schema.sequenceTables.includes(table) ? '9007199254740994' : null],
    ...cols.map((col) => {
      const money = MONEY_FIELDS.has(`${table}.${col.name}`);
      return ['column', table, col.name, money ? 'decimal' : col.type === 'TEXT' ? 'varchar' : 'bigint',
        money ? 15 : null, money ? 2 : null, col.notnull || col.pk ? 'NO' : 'YES'];
    }),
  ]);
  const input = () => envelopes.map((row) => JSON.stringify(row)).join('\r\n');
  assert.equal(Object.keys(toSnapshot(input(), schema).tables).length, 15);
  assert.equal(toSnapshot(input(), schema).nextIds.products, '9007199254740994');
  const fixtureRow = Object.fromEntries(schema.tables.products.map(({ name, type, notnull, pk }) => [
    name, notnull || pk ? type === 'INTEGER' ? '0' : '' : null,
  ]));
  Object.assign(fixtureRow, { name: 'Dòng 1\nDòng 2', id: '9007199254740993', cost_price: '100001' });
  envelopes.push(['row', 'products', fixtureRow]);
  const [product] = toSnapshot(input(), schema).tables.products;
  assert.equal(product.id, '9007199254740993');
  assert.equal(product.cost_price, '100001');
  assert.equal(product.name, 'Dòng 1\nDòng 2');
  envelopes.at(-1)[2].image_filename = 'fixture.png';
  assert.equal(toSnapshot(input(), schema).tables.products[0].image_filename, 'fixture.png');
  envelopes.pop();
  envelopes.find((x) => x[0] === 'column' && x[1] === 'card_products' && x[2] === 'price')[5] = 3;
  assert.throws(() => toSnapshot(input(), schema), /card_products.price/);
  console.log('MySQL fixture exporter self-test passed');
}

try {
  const [mysql, loginPath, database, output, port = '3306', ...extra] = process.argv.slice(2);
  if (mysql === '--self-test' && loginPath === undefined) {
    selfTest();
  } else {
    requireExport(mysql && loginPath && database && output && extra.length === 0,
      'Usage: node export-mysql.cjs <mysql-executable> <login-path> <fixture-schema> <new-json-file> [port] | --self-test');
    requireExport(FIXTURE_SCHEMA.test(database), 'Source must be a taphoa_migration_fixture schema');
    requireExport(/^[a-zA-Z0-9_-]{1,32}$/.test(loginPath), 'Invalid MySQL login path name');
    requireExport(/^\d{1,5}$/.test(port) && Number(port) > 0 && Number(port) < 65536, 'Invalid MySQL port');
    const schema = contract();
    const env = { ...process.env };
    for (const key of Object.keys(env)) if (key.toUpperCase() === 'MYSQL_PWD') delete env[key];
    const result = spawnSync(mysql, [
      '--no-defaults', `--login-path=${loginPath}`, '--protocol=TCP', '--host=127.0.0.1', `--port=${port}`,
      `--database=${database}`, '--default-character-set=utf8mb4', '--connect-timeout=5', '--skip-reconnect',
      '--batch', '--raw', '--skip-column-names', '--binary-mode', '--local-infile=0',
    ], { input: snapshotSql(schema), encoding: 'utf8', timeout: 90_000, maxBuffer: MAX_FIXTURE_BYTES + 1024 * 1024, env });
    requireExport(result.status === 0, 'MySQL fixture export failed; verify client path, login path and schema access');
    const json = JSON.stringify(toSnapshot(result.stdout, schema)) + '\n';
    requireExport(Buffer.byteLength(json) <= MAX_FIXTURE_BYTES, 'Fixture exceeds staging importer size limit');
    writeFileSync(output, json, { flag: 'wx', mode: 0o600 });
    console.log('Synthetic MySQL fixture exported without replacing an existing file');
  }
} catch (error) {
  console.error(error instanceof ExportError ? error.message : 'Could not export the MySQL fixture');
  process.exitCode = 1;
}
