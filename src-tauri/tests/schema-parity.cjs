const assert = require('node:assert/strict');
const { readFileSync, readdirSync } = require('node:fs');
const { join } = require('node:path');
const { DatabaseSync } = require('node:sqlite');

const flywayDir = join(__dirname, '../../be/src/main/resources/db/migration');
const sqliteDir = join(__dirname, '../migrations');

// These Flyway files use unquoted table/column identifiers. Split definitions
// only at top-level commas so DECIMAL(15, 2) and composite keys stay intact.
function definitions(sql) {
  const parts = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < sql.length; i++) {
    if (sql[i] === '(') depth++;
    if (sql[i] === ')') depth--;
    if (sql[i] === ',' && depth === 0) {
      parts.push(sql.slice(start, i).trim());
      start = i + 1;
    }
  }
  parts.push(sql.slice(start).trim());
  return parts;
}

function column(definition) {
  const match = definition.match(/^(\w+)\s+(BIGINT|INT|VARCHAR|TEXT|DATETIME|TIMESTAMP|DECIMAL|BOOLEAN)\b/i);
  assert.ok(match, `Unexpected column definition: ${definition}`);
  return { name: match[1], type: match[2].toUpperCase(), required: /\bNOT NULL\b|\bPRIMARY KEY\b/i.test(definition) };
}

function mysqlColumns() {
  const tables = new Map();
  const versions = readdirSync(flywayDir).filter((file) => /^V\d+__.*\.sql$/.test(file))
    .sort((a, b) => parseInt(a.slice(1), 10) - parseInt(b.slice(1), 10));
  assert.equal(versions.length, 18);
  for (const file of versions) {
    const sql = readFileSync(join(flywayDir, file), 'utf8').replace(/^\s*--.*$/gm, '');
    for (const statement of sql.split(';').map((part) => part.trim())) {
      const create = statement.match(/^CREATE TABLE (\w+)\s*\(([\s\S]*)\)$/i);
      if (create) {
        assert.ok(!tables.has(create[1]), `Duplicate table ${create[1]}`);
        const cols = definitions(create[2])
          .filter((part) => !/^(?:CONSTRAINT|PRIMARY KEY|UNIQUE KEY|INDEX)\b/i.test(part))
          .map(column);
        tables.set(create[1], new Map(cols.map((col) => [col.name, col])));
      } else if (/^ALTER TABLE\b/i.test(statement)) {
        const [, name, clauses] = statement.match(/^ALTER TABLE (\w+)\s+([\s\S]*)$/i);
        const cols = tables.get(name);
        assert.ok(cols, `Unknown table ${name} in ${file}`);
        for (const definition of definitions(clauses)) {
          const change = definition.match(/^(ADD COLUMN|MODIFY)\s+(.+)$/is);
          if (change) {
            const col = column(change[2]);
            assert.equal(cols.has(col.name), change[1].toUpperCase() === 'MODIFY', `${name}.${col.name}`);
            cols.set(col.name, col);
          } else {
            assert.match(definition, /^(?:ADD CONSTRAINT|DROP FOREIGN KEY)\b/i);
          }
        }
      }
    }
  }
  return tables;
}

const db = new DatabaseSync(':memory:', { enableForeignKeyConstraints: true });
try {
  for (const file of readdirSync(sqliteDir).filter((name) => /^\d+_.*\.sql$/.test(name)).sort()) {
    db.exec(readFileSync(join(sqliteDir, file), 'utf8'));
  }
  const baseline = mysqlColumns();
  const actualTables = db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
    .all().map(({ name }) => name).sort();
  assert.deepEqual(actualTables, [...baseline.keys()].sort(), 'Business table names');

  let columnCount = 0;
  for (const [table, expected] of baseline) {
    const actual = db.prepare('SELECT * FROM pragma_table_info(?)').all(table);
    assert.deepEqual(actual.map(({ name }) => name).sort(), [...expected.keys()].sort(), table);
    columnCount += actual.length;
    for (const col of actual) {
      const source = expected.get(col.name);
      const integer = ['BIGINT', 'INT', 'DECIMAL', 'BOOLEAN'].includes(source.type);
      assert.equal(col.type, integer ? 'INTEGER' : 'TEXT', `${table}.${col.name} storage type`);
      assert.equal(Boolean(col.notnull || col.pk), source.required, `${table}.${col.name} nullability`);
    }
  }

  // SQLite stores exact hundredths of VND and leaves bootstrap to the caller.
  assert.equal(db.prepare('SELECT count(*) AS count FROM card_products').get().count, 0);
  assert.equal(db.prepare('SELECT count(*) AS count FROM shop_settings').get().count, 0);
  assert.equal(db.prepare('SELECT count(*) AS count FROM shop_qr_config').get().count, 0);
  assert.throws(() => db.exec("INSERT INTO customers(name) VALUES ('Thiếu thời gian')"), /NOT NULL/);
  db.exec("INSERT INTO card_products(telco, denomination, price, created_at) VALUES ('TEST', 10000, 1000001, '2026-11-27 00:00:00')");
  assert.equal(db.prepare('SELECT price FROM card_products').get().price, 1000001);
  assert.throws(() => db.exec('UPDATE card_products SET price = 10000.01'), /cannot store REAL value/);
  console.log(`Schema fixture matches ${baseline.size} Flyway tables and ${columnCount} columns (names, mapped types, nullability)`);
} finally {
  db.close();
}
