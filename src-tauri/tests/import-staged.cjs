const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { closeSync, existsSync, fstatSync, linkSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readSync, readdirSync, realpathSync, rmdirSync, statSync, unlinkSync, writeFileSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join, resolve } = require('node:path');
const { DatabaseSync } = require('node:sqlite');
const { reference, report, compare, compareSnapshot } = require('./verify-staged.cjs');

// Synthetic fixture contract:
// { format: "phuc-son-synthetic-snapshot-v2", schemaVersion: 3,
//   moneyUnit: "VND/100", tables: { customers: [ { id: "1", ... } ], ... },
//   nextIds: { customers: "2", ... } }
// Supply every business table and every column per row. Use null for known
// nullable fields. Every INTEGER is a canonical signed decimal string, even
// identifiers and booleans ("0"/"1"). Money is hundredths of VND. Every TEXT
// value must be a string. Schema seed data and defaults are provided by the
// fixture. Images must accompany the fixture in the legacy product-images directory.
const FORMAT = 'phuc-son-synthetic-snapshot-v2';
const MAX_FIXTURE_BYTES = 16 * 1024 * 1024;
const MAX_IMAGE_BYTES = 5 * 1024 * 1024;
const MIGRATION_DIR = join(__dirname, '../migrations');
const MIN_INTEGER = -(1n << 63n);
const MAX_INTEGER = (1n << 63n) - 1n;

class FixtureError extends Error {}

function requireFixture(condition, message) {
  if (!condition) throw new FixtureError(message);
}

function fixtureMigrations() {
  return readdirSync(MIGRATION_DIR).filter((name) => /^\d+_.*\.sql$/.test(name)).sort();
}

function businessTables(db) {
  return db.prepare(
    "SELECT name FROM sqlite_schema WHERE type = 'table' AND substr(name, 1, 7) != 'sqlite_' ORDER BY name",
  ).all().map(({ name }) => name);
}

function sequenceTables(db) {
  return db.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND sql LIKE '%AUTOINCREMENT%'")
    .all().map(({ name }) => name);
}

function quote(name) {
  return '"' + name.replaceAll('"', '""') + '"';
}

function exactKeys(object, expected, label) {
  requireFixture(object && typeof object === 'object' && !Array.isArray(object), `Invalid ${label}`);
  requireFixture(Object.keys(object).length === expected.length && expected.every((key) => Object.hasOwn(object, key)),
    `Incomplete or unexpected fields in ${label}`);
}

function valueFor(value, column, table) {
  const field = `${table}.${column.name}`;
  if (value === null) {
    requireFixture(!column.notnull && !column.pk, `Unexpected null for ${field}`);
    return null;
  }
  if (column.type === 'TEXT') {
    requireFixture(typeof value === 'string', `Expected text for ${field}`);
    return value;
  }
  requireFixture(column.type === 'INTEGER' && typeof value === 'string' && /^(?:0|-?[1-9]\d{0,18})$/.test(value),
    `Expected canonical integer string for ${field}`);
  const integer = BigInt(value);
  requireFixture(integer >= MIN_INTEGER && integer <= MAX_INTEGER, `Integer outside SQLite range for ${field}`);
  return integer;
}

function writeSnapshot(db, snapshot) {
  const migrations = fixtureMigrations();
  exactKeys(snapshot, ['format', 'schemaVersion', 'moneyUnit', 'tables', 'nextIds'], 'snapshot');
  requireFixture(snapshot.format === FORMAT, 'Only the synthetic fixture format is supported');
  requireFixture(snapshot.schemaVersion === migrations.length, 'Incompatible fixture schema version');
  requireFixture(snapshot.moneyUnit === 'VND/100', 'Expected hundredths of VND');

  db.exec('BEGIN IMMEDIATE; PRAGMA defer_foreign_keys = ON');
  try {
    for (const file of migrations) db.exec(readFileSync(join(MIGRATION_DIR, file), 'utf8'));
    const tables = businessTables(db);
    exactKeys(snapshot.tables, tables, 'table list');
    const columns = db.prepare('SELECT * FROM pragma_table_info(?) ORDER BY cid');
    for (const table of tables) {
      const rows = snapshot.tables[table];
      requireFixture(Array.isArray(rows), `Expected a row array for ${table}`);
      const metadata = columns.all(table);
      const fields = metadata.map(({ name }) => name);
      const insert = db.prepare(
        `INSERT INTO ${quote(table)} (${fields.map(quote).join(', ')}) VALUES (${fields.map(() => '?').join(', ')})`,
      );
      for (const row of rows) {
        exactKeys(row, fields, `${table} row`);
        try {
          insert.run(...metadata.map((column) => valueFor(row[column.name], column, table)));
        } catch (error) {
          if (error instanceof FixtureError) throw error;
          throw new FixtureError(`Could not insert fixture row in ${table}`);
        }
      }
    }
    requireFixture(db.prepare('PRAGMA foreign_key_check').get() === undefined, 'Fixture foreign key check failed');
    const sequences = sequenceTables(db);
    exactKeys(snapshot.nextIds, sequences, 'auto-increment table list');
    const read = db.prepare('SELECT seq FROM sqlite_sequence WHERE name = ?');
    read.setReadBigInts(true);
    const clear = db.prepare('DELETE FROM sqlite_sequence WHERE name = ?');
    const insert = db.prepare('INSERT INTO sqlite_sequence(name, seq) VALUES (?, ?)');
    for (const table of sequences) {
      const value = snapshot.nextIds[table];
      requireFixture(typeof value === 'string' && /^[1-9]\d{0,18}$/.test(value), `Invalid next ID for ${table}`);
      const nextId = BigInt(value);
      requireFixture(nextId <= MAX_INTEGER && nextId > (read.get(table)?.seq ?? 0n),
        `Next ID out of range or already used in ${table}`);
      clear.run(table);
      insert.run(table, nextId - 1n);
    }
    db.exec(`PRAGMA user_version = ${migrations.length}; COMMIT`);
  } catch (error) {
    db.exec('ROLLBACK');
    throw error;
  }
}

function readImage(root, name) {
  const path = join(root, name);
  requireFixture(lstatSync(path, { throwIfNoEntry: false })?.isFile(), 'Missing or invalid fixture image file');
  requireFixture(realpathSync(path) === path, 'Fixture image resolves outside its declared path');
  const file = openSync(path, 'r');
  try {
    const info = fstatSync(file);
    requireFixture(info.isFile() && info.size > 0 && info.size <= MAX_IMAGE_BYTES, 'Invalid fixture image size');
    const bytes = Buffer.alloc(info.size + 1);
    let read = 0;
    while (read < bytes.length) {
      const count = readSync(file, bytes, read, bytes.length - read, null);
      if (!count) break;
      read += count;
    }
    requireFixture(read === info.size, 'Fixture image changed during read');
    return bytes.subarray(0, read);
  } finally {
    closeSync(file);
  }
}

function stageImages(snapshot, source, destination, created) {
  const filenames = new Set();
  for (const [table, prefix] of [['products', ''], ['product_variants', 'v']]) {
    for (const { id, image_filename: name } of snapshot.tables[table]) {
      if (!name?.trim()) continue;
      const ext = /\.(jpe?g|png|webp)$/.exec(name)?.[1];
      requireFixture(ext && name === `${prefix}${id}.${ext}` && /^[1-9]\d*$/.test(id),
        `Invalid legacy image reference in ${table}`);
      filenames.add(name);
    }
  }
  if (!filenames.size) return;
  requireFixture(source && lstatSync(source, { throwIfNoEntry: false })?.isDirectory(), 'Fixture images directory is required');
  const root = realpathSync(source);
  mkdirSync(destination);
  const stagedRoot = realpathSync(destination);
  for (const name of filenames) {
    const bytes = readImage(root, name);
    const ext = name.split('.').at(-1);
    const valid = ext === 'png' ? bytes.subarray(0, 8).equals(Buffer.from('89504e470d0a1a0a', 'hex'))
      : ext === 'webp' ? bytes.toString('ascii', 0, 4) === 'RIFF' && bytes.toString('ascii', 8, 12) === 'WEBP'
        : bytes.subarray(0, 3).equals(Buffer.from('ffd8ff', 'hex'));
    requireFixture(valid, 'Fixture image type does not match its filename');
    const dest = join(destination, name);
    const file = openSync(dest, 'wx', 0o600);
    created.push(dest);
    try {
      writeFileSync(file, bytes);
    } finally {
      closeSync(file);
    }
    const expected = createHash('sha256').update(bytes).digest('hex');
    const actual = createHash('sha256').update(readImage(stagedRoot, name)).digest('hex');
    requireFixture(actual === expected, 'Staged image hash mismatch');
  }
}

function stage(snapshot, destination, manifest, imageSource) {
  // The caller provides the new directory. An existing directory, symlink or
  // file is rejected by mkdir before SQLite can open a database.
  const directory = resolve(destination);
  try {
    mkdirSync(directory);
  } catch (error) {
    if (error.code === 'EEXIST') throw new FixtureError('Destination directory already exists');
    throw error;
  }
  const pending = join(directory, 'pending.sqlite3');
  const output = join(directory, 'staged.sqlite3');
  const imageDestination = join(directory, 'product-images');
  const createdImages = [];
  let published = false;
  try {
    const db = new DatabaseSync(pending, { enableForeignKeyConstraints: true });
    try {
      writeSnapshot(db, snapshot);
    } finally {
      db.close();
    }

    const baseline = reference();
    try {
      const staged = new DatabaseSync(pending, { readOnly: true });
      try {
        const actual = report(staged, baseline);
        compareSnapshot(actual, snapshot, baseline);
        if (manifest) compare(actual, JSON.parse(readFileSync(manifest, 'utf8')));
      } finally {
        staged.close();
      }
    } catch (error) {
      throw new FixtureError('Staged SQLite or expected manifest verification failed', { cause: error });
    } finally {
      baseline.close();
    }
    stageImages(snapshot, imageSource, imageDestination, createdImages);

    // Linking within the new directory publishes the verified file without
    // replacing a pre-existing destination, including on Windows.
    linkSync(pending, output);
    published = true;
  } finally {
    if (existsSync(pending)) unlinkSync(pending);
    if (!published) {
      for (const file of createdImages) unlinkSync(file);
      if (existsSync(imageDestination)) rmdirSync(imageDestination);
      rmdirSync(directory);
    }
  }
  return output;
}

function emptyFixture() {
  const db = new DatabaseSync(':memory:');
  try {
    const migrations = fixtureMigrations();
    for (const file of migrations) db.exec(readFileSync(join(MIGRATION_DIR, file), 'utf8'));
    return {
      format: FORMAT,
      schemaVersion: migrations.length,
      moneyUnit: 'VND/100',
      tables: Object.fromEntries(businessTables(db).map((name) => [name, []])),
      nextIds: Object.fromEntries(sequenceTables(db).map((name) => [name, '1'])),
    };
  } finally {
    db.close();
  }
}

function selfTest() {
  const root = mkdtempSync(join(tmpdir(), 'phuc-son-fixture-'));
  const valid = join(root, 'valid');
  const invalid = join(root, 'invalid');
  const output = join(valid, 'staged.sqlite3');
  const wrongManifest = join(root, 'wrong.json');
  const images = join(root, 'source-images');
  const productImage = join(images, '1.png');
  const variantImage = join(images, 'v1.png');
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jBh8AAAAASUVORK5CYII=', 'base64');
  try {
    const snapshot = emptyFixture();
    snapshot.tables.customers.push({
      id: '9007199254740993', name: 'Khách thử', note: null, parent_name: null, trashed_at: null,
      created_at: '2026-01-01', updated_at: '2026-01-01',
    });
    snapshot.tables.debts.push({
      id: '1', customer_id: '9007199254740993', amount: '100001', debt_type: 'PERSONAL',
      sale_id: null, product_note: null, customer_note: null, picker_name: null, paid: '0',
      occurred_at: '2026-01-01', paid_at: null, created_at: '2026-01-01', updated_at: '2026-01-01',
    });
    snapshot.nextIds.customers = '9007199254740999';
    snapshot.nextIds.debts = '2';
    snapshot.nextIds.products = snapshot.nextIds.product_variants = '2';
    snapshot.tables.products.push({
      id: '1', barcode: 'fixture-1', sku: null, name: 'Hàng thử', category: null, cost_price: '100',
      sell_price: '200', stock_qty: '1', unit: null, active: '1', real_barcode: null, image_filename: '1.png',
      has_physical_barcode: '1', created_at: '2026-01-01', updated_at: '2026-01-01',
    });
    snapshot.tables.product_variants.push({
      id: '1', product_id: '1', name: 'Kiểu thử', image_filename: 'v1.png', sell_price: null, cost_price: null, sort_order: '0',
    });
    mkdirSync(images);
    writeFileSync(productImage, png);
    assert.throws(() => stage(snapshot, invalid), /images directory is required/);
    assert.throws(() => stage(snapshot, invalid, undefined, images), /Missing or invalid fixture image file/);
    assert.equal(existsSync(invalid), false);
    writeFileSync(variantImage, 'invalid');
    assert.throws(() => stage(snapshot, invalid, undefined, images), /type does not match/);
    assert.equal(existsSync(invalid), false);
    snapshot.tables.product_variants[0].image_filename = '../v1.png';
    assert.throws(() => stage(snapshot, invalid, undefined, images), /Invalid legacy image reference/);
    snapshot.tables.product_variants[0].image_filename = 'v1.png';
    writeFileSync(variantImage, png);
    assert.equal(stage(snapshot, valid, undefined, images), output);
    for (const name of ['1.png', 'v1.png']) {
      assert.deepEqual(readFileSync(join(valid, 'product-images', name)), png);
    }
    const db = new DatabaseSync(output);
    try {
      const query = db.prepare('SELECT customer_id, amount FROM debts');
      query.setReadBigInts(true);
      assert.deepEqual(Object.values(query.get()), [9007199254740993n, 100001n]);
      const sequence = db.prepare("SELECT seq FROM sqlite_sequence WHERE name = 'customers'");
      sequence.setReadBigInts(true);
      assert.equal(sequence.get().seq, 9007199254740998n);
      db.exec('BEGIN');
      const create = db.prepare("INSERT INTO customers(name, created_at, updated_at) VALUES ('Next fixture', '2026-01-01', '2026-01-01')");
      create.setReadBigInts(true);
      assert.equal(create.run().lastInsertRowid, 9007199254740999n);
      db.exec('ROLLBACK');
    } finally {
      db.close();
    }
    assert.throws(() => stage(snapshot, valid), /already exists/);
    writeFileSync(wrongManifest, JSON.stringify({ schemaVersion: 0 }));
    assert.throws(() => stage(snapshot, invalid, wrongManifest), /expected manifest verification failed/);
    assert.equal(existsSync(invalid), false);
    snapshot.nextIds.customers = '9007199254740993';
    assert.throws(() => stage(snapshot, invalid), /Next ID out of range or already used in customers/);
    assert.equal(existsSync(invalid), false);
    snapshot.nextIds.customers = '9007199254740999';
    snapshot.tables.debts[0].customer_id = '2';
    assert.throws(() => stage(snapshot, invalid), /foreign key check failed/);
    assert.equal(existsSync(invalid), false);
    snapshot.tables.debts[0].amount = 100001;
    assert.throws(() => stage(snapshot, invalid), /canonical integer string/);
    delete snapshot.tables.debts;
    assert.throws(() => stage(snapshot, invalid), /table list/);
    assert.equal(existsSync(invalid), false);
    console.log('Synthetic staging importer self-test passed');
  } finally {
    for (const name of ['1.png', 'v1.png']) {
      const file = join(valid, 'product-images', name);
      if (existsSync(file)) unlinkSync(file);
    }
    if (existsSync(join(valid, 'product-images'))) rmdirSync(join(valid, 'product-images'));
    if (existsSync(productImage)) unlinkSync(productImage);
    if (existsSync(variantImage)) unlinkSync(variantImage);
    if (existsSync(images)) rmdirSync(images);
    if (existsSync(wrongManifest)) unlinkSync(wrongManifest);
    if (existsSync(output)) unlinkSync(output);
    if (existsSync(valid)) rmdirSync(valid);
    rmdirSync(root);
  }
}

try {
  const args = process.argv.slice(2);
  const imageFlag = args.indexOf('--images');
  const imageSource = imageFlag < 0 ? undefined : args.splice(imageFlag, 2)[1];
  const [source, destination, manifest, ...extra] = args;
  if (source === '--self-test' && !destination) {
    selfTest();
  } else {
    requireFixture(source && destination && extra.length === 0 && (imageFlag < 0 || imageSource),
      'Usage: node import-staged.cjs <synthetic.json> <new-directory> [expected.json] [--images <directory>] | --self-test');
    const input = statSync(source);
    requireFixture(input.isFile() && input.size <= MAX_FIXTURE_BYTES, 'Fixture must be a regular JSON file of at most 16 MiB');
    const bytes = readFileSync(source);
    requireFixture(bytes.length <= MAX_FIXTURE_BYTES, 'Fixture exceeds 16 MiB');
    const snapshot = JSON.parse(bytes.toString('utf8'));
    stage(snapshot, destination, manifest, imageSource);
    console.log('Synthetic staged database created and verified as staged.sqlite3');
  }
} catch (error) {
  console.error(error instanceof FixtureError ? error.message : 'Could not import the synthetic fixture');
  process.exitCode = 1;
}
