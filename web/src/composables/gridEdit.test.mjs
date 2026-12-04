// Tests for editing a result's cells (gridEdit.ts) with vector columns: they
// are never in the WHERE (by the driver's mark or the type name), and the
// changes and new rows send a vector as its numbers. Run: `node --test
// src/composables/gridEdit.test.mjs` from web/ (Node 23.6+ strips the
// TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// gridEdit.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files. The texts come back as their keys, and the
// connections store is the one a test puts in `globalThis.__conns`.
register('data:text/javascript,' + encodeURIComponent(`
const stubs = {
  '../i18n': 'export const t = (k, o) => o ? k + " " + JSON.stringify(o) : k;',
  '../stores/connections': 'export const dbKey = () => ""; export const useConnectionsStore = () => globalThis.__conns ?? ({});',
};
export async function resolve(spec, ctx, next) {
  if (stubs[spec]) return { url: 'data:text/javascript,' + encodeURIComponent(stubs[spec]), shortCircuit: true };
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { buildChanges, buildInsertBytes, buildInserts, coerceNew, comparableType, inferColumnSources, inferTarget, keyCell, keysFromStatement, resolveEditing, resultStatement, rowKey, skippedKeyColumns } = await import('./gridEdit.ts');

const target = { kind: 'table', schema: 'public', name: 'docs' };
const columns = [
  { name: 'id', type_name: 'int4' },
  { name: 'title', type_name: 'text' },
  // pgvector: the type name says it.
  { name: 'embedding', type_name: 'vector(3)' },
  // A driver's mark on a type name that doesn't say it (MySQL 9's binary wire, Redis…).
  { name: 'emb2', type_name: 'blob_or_whatever', vector: { dims: 2, element: 'f32' } },
  // Sparse: its text goes as it is.
  { name: 'sparse', type_name: 'sparsevec(5)' },
];
const rows = [
  [1, 'a', '[0.1,0.2,0.3]', '[1,2]', '{1:0.5}/5'],
  [2, 'b', '[0.4,0.5,0.6]', '[3,4]', null],
];
const byPk = { target, keyColumns: ['id'], all: false, note: null, identity: [] };
const byAll = { target, keyColumns: columns.map((c) => c.name), all: true, note: 'no pk', identity: [] };

test('vector columns are never comparable in a WHERE', () => {
  assert.equal(comparableType(columns[0], 'postgres'), true);
  assert.equal(comparableType(columns[1], 'postgres'), true);
  assert.equal(comparableType(columns[2], 'postgres'), false);
  assert.equal(comparableType(columns[3], 'mysql'), false);
  assert.equal(comparableType(columns[4], 'postgres'), false);
  assert.equal(comparableType({ name: 'v', type_name: 'VECTOR(3, FLOAT32)' }, 'oracle'), false);
  // Binary stays as it was.
  assert.equal(comparableType({ name: 'b', type_name: 'bytea' }, 'postgres'), false);
});

test('timestamp is a row version on SAP ASE only: SAP SQL Anywhere finds the row by it', () => {
  const cols = [{ name: 'id', type_name: 'int' }, { name: 'alta', type_name: 'timestamp' }];
  const all = { target, keyColumns: ['id', 'alta'], all: true, note: 'no pk', identity: [] };
  const row = [1, '2026-12-03 10:00:00.000'];
  // SAP ASE (driver `sybase`): a row version, left out of the WHERE.
  assert.equal(comparableType(cols[1], 'sybase', 'sybase'), false);
  assert.deepEqual(skippedKeyColumns(cols, all, 'sybase', 'sybase'), ['alta']);
  assert.deepEqual(rowKey(cols, row, all, 'sybase', 'sybase'), [['id', 1]]);
  // SAP SQL Anywhere (driver `sqlanywhere`, the same dialect): a date, in the WHERE.
  assert.equal(comparableType(cols[1], 'sybase', 'sqlanywhere'), true);
  assert.deepEqual(skippedKeyColumns(cols, all, 'sybase', 'sqlanywhere'), []);
  assert.deepEqual(rowKey(cols, row, all, 'sybase', 'sqlanywhere'), [['id', 1], ['alta', row[1]]]);
  const [ch] = buildChanges(cols, [row], { 0: { 0: 2 } }, all, 'sybase', new Set(), 'sqlanywhere');
  assert.deepEqual(ch.key, [['id', 1], ['alta', row[1]]]);
  // SQL Server's dialect needs no driver: every variant's timestamp is a row version.
  assert.equal(comparableType(cols[1], 'mssql', 'azuresql'), false);
  assert.equal(comparableType(cols[1], 'mssql'), false);
});

test('a table without a key: the WHERE leaves the vector columns out', () => {
  assert.deepEqual(rowKey(columns, rows[0], byAll, 'postgres'), [['id', 1], ['title', 'a']]);
  assert.deepEqual(skippedKeyColumns(columns, byAll, 'postgres'), ['embedding', 'emb2', 'sparse']);
  assert.deepEqual(skippedKeyColumns(columns, byPk, 'postgres'), []);
});

test('a primary key on a vector column cannot find the row', () => {
  const setup = { ...byPk, keyColumns: ['emb2'] };
  assert.throws(() => rowKey(columns, rows[0], setup, 'mysql'), /core:gridEdit\.keyNotComparable .*"emb2"/);
  const onlyVectors = { ...byAll, keyColumns: ['embedding', 'emb2'] };
  assert.throws(() => rowKey(columns, rows[0], onlyVectors, ''), /core:gridEdit\.noComparableColumns/);
});

// Ahnlich keys every entry by its vector: the driver says so
// (`vector_is_key`), and that primary key finds the row by its numbers.
const store = { kind: 'collection', schema: 'public', name: 'docs' };
const entryColumns = [
  { name: 'key', type_name: 'vector(3)', vector: { dims: 3, element: 'f32' } },
  { name: 'title', type_name: 'string' },
];
const entries = [['[0.1,0.2,0.3]', 'a'], ['[1,-2.5,0.03]', 'b']];
const byVector = { target: store, keyColumns: ['key'], all: false, note: null, identity: [], vectorKey: true };

test('a vector that is the row identity finds the row by its numbers', () => {
  assert.deepEqual(rowKey(entryColumns, entries[0], byVector, 'ahnlich'), [['key', [0.1, 0.2, 0.3]]]);
  assert.deepEqual(rowKey(entryColumns, entries[1], byVector, 'ahnlich'), [['key', [1, -2.5, 0.03]]]);
  // The whole float32, written out, is the same number.
  assert.deepEqual(rowKey(entryColumns, ['[0.10000000149011612,0.5,2]', 'a'], byVector, 'ahnlich'), [['key', [0.10000000149011612, 0.5, 2]]]);
  // A text that isn't one float32 per number can't be trusted to find it.
  assert.throws(() => rowKey(entryColumns, ['[0.1000000001,0.2,0.3]', 'a'], byVector, 'ahnlich'), /core:gridEdit\.keyNotComparable .*"key"/);
  assert.throws(() => rowKey(entryColumns, [null, 'a'], byVector, 'ahnlich'), /core:gridEdit\.keyNotComparable/);
  // Not float32, or sparse: no.
  const f64 = [{ ...entryColumns[0], vector: { dims: 3, element: 'f64' } }, entryColumns[1]];
  assert.throws(() => rowKey(f64, entries[0], byVector, 'ahnlich'), /core:gridEdit\.keyNotComparable/);
  const sparse = [{ ...entryColumns[0], vector: { dims: 3, element: 'f32', sparse: true } }, entryColumns[1]];
  assert.throws(() => rowKey(sparse, entries[0], byVector, 'ahnlich'), /core:gridEdit\.keyNotComparable/);
  // Without the driver's word, a vector key still can't identify the row.
  const { vectorKey: _, ...plain } = byVector;
  assert.throws(() => rowKey(entryColumns, entries[0], plain, 'ahnlich'), /core:gridEdit\.keyNotComparable/);
  // Every column as the key (no primary key): vectors stay out of it.
  const all = { ...byVector, keyColumns: ['key', 'title'], all: true };
  assert.deepEqual(rowKey(entryColumns, entries[0], all, 'ahnlich'), [['title', 'a']]);
});

test('an edit and a delete of an entry go by its vector', () => {
  const [ch] = buildChanges(entryColumns, entries, { 1: { 1: 'B' } }, byVector, 'ahnlich');
  assert.deepEqual(ch.key, [['key', [1, -2.5, 0.03]]]);
  assert.deepEqual(ch.set, [['title', 'B']]);
  assert.deepEqual(ch.row, [['key', [1, -2.5, 0.03]], ['title', 'b']]);
});

test('editing learns from the driver whether its vector is the key', async () => {
  const cols = [
    { name: 'key', data_type: 'vector(3)', nullable: false, primary_key: true, auto_increment: false, default_value: null },
    { name: 'title', data_type: 'string', nullable: true, primary_key: false, auto_increment: false, default_value: null },
  ];
  const conns = (vectorIsKey) => ({
    findObject: async () => ({ kind: 'collection', schema: 'public', name: 'docs', parent: null }),
    loadColumns: async () => cols,
    driverOf: () => ({ id: 'x', vector_is_key: vectorIsKey }),
  });
  try {
    globalThis.__conns = conns(true);
    const setup = await resolveEditing('c1', 'default', store, ['key', 'title']);
    assert.equal(setup.vectorKey, true);
    assert.deepEqual(setup.keyColumns, ['key']);
    globalThis.__conns = conns(undefined);
    assert.equal((await resolveEditing('c1', 'default', store, ['key', 'title'])).vectorKey, false);
  } finally {
    delete globalThis.__conns;
  }
});

test('an edited vector goes to update_script as its numbers', () => {
  const edits = { 0: { 2: '[1,0,0]', 3: '[5,6]', 1: 'A' }, 1: { 4: '{2:1}/5' } };
  const changes = buildChanges(columns, rows, edits, byPk, 'postgres');
  assert.deepEqual(changes[0].key, [['id', 1]]);
  assert.deepEqual(changes[0].set, [['title', 'A'], ['embedding', [1, 0, 0]], ['emb2', [5, 6]]]);
  // The whole row (engines that rewrite it) has the vectors as numbers too.
  assert.deepEqual(changes[0].row, [['id', 1], ['title', 'a'], ['embedding', [0.1, 0.2, 0.3]], ['emb2', [1, 2]], ['sparse', '{1:0.5}/5']]);
  assert.deepEqual(changes[1].set, [['sparse', '{2:1}/5']]);
  // Set to NULL stays NULL.
  assert.deepEqual(buildChanges(columns, rows, { 1: { 2: null } }, byPk, 'postgres')[0].set, [['embedding', null]]);
});

test('without a key, the edit of a vector keeps it out of the WHERE', () => {
  const [ch] = buildChanges(columns, rows, { 1: { 2: '[0,0,1]' } }, byAll, 'postgres');
  assert.deepEqual(ch.key, [['id', 2], ['title', 'b']]);
  assert.deepEqual(ch.set, [['embedding', [0, 0, 1]]]);
});

test('a new row sends its vectors as numbers', () => {
  const inserts = buildInserts(columns, [{ 0: 3, 2: '[0.7,0.8,0.9]', 3: '[7,8]', 4: '{1:1}/5' }, {}]);
  assert.deepEqual(inserts, [[['id', 3], ['embedding', [0.7, 0.8, 0.9]], ['emb2', [7, 8]], ['sparse', '{1:1}/5']]]);
});

test('a new row keeps a vector typed as text (the grid checks it)', () => {
  // `VECTOR(3, FLOAT32)` says FLOAT, but it isn't a number.
  assert.equal(coerceNew('VECTOR(3, FLOAT32)', '[1,2,3]'), '[1,2,3]');
  assert.equal(coerceNew('vector(3)', '[1,2,3]'), '[1,2,3]');
  assert.equal(coerceNew('int', '42'), 42);
});

test("Weaviate: a Get's or a REST list's collection is the rows' (each unit its own result)", () => {
  const col = (name) => ({ target: { kind: 'collection', schema: null, name }, reason: null });
  assert.deepEqual(inferTarget('{ Get { Article(limit: 5) { title _additional { id } } } }', 0, 'graphql'), col('Article'));
  assert.deepEqual(inferTarget('{\n  Get {\n    Book {\n      title\n    }\n  }\n}', 0, 'graphql'), col('Book'));
  const two = 'GET /v1/schema\n\nGET /v1/objects?limit=3&class=Author';
  assert.deepEqual(inferTarget(two, 1, 'graphql'), col('Author'));
  // Nothing to edit: an Aggregate, the schema.
  assert.deepEqual(inferTarget('{ Aggregate { Article { meta { count } } } }', 0, 'graphql'), { target: null, reason: 'core:gridEdit.noTable' });
  // The browse: a SEARCH (gRPC), its properties' types in comments above it.
  const search = '# title: text (word)\n# by: Author\nSEARCH\n{\n  "collection": "Article",\n  "limit": 100,\n  "properties": {"refProperties": [{"referenceProperty": "by", "targetCollection": "Author"}]}\n}';
  assert.deepEqual(inferTarget(search, 0, 'graphql'), col('Article'));
  assert.deepEqual(inferTarget('SEARCH {"limit": 1, "collection": "Book"}', 0, 'graphql'), col('Book'));
  assert.deepEqual(inferTarget('AGGREGATE {"collection": "Book", "objectsCount": true}', 0, 'graphql'), { target: null, reason: 'core:gridEdit.noTable' });
  assert.equal(inferTarget(two, 0, 'graphql').target, null);
});

test('a nested block comment is one comment where the dialect nests them, as the server reads it', () => {
  const table = (name) => ({ target: { kind: 'table', schema: null, name }, reason: null });
  for (const dialect of ['db2', 'postgres', 'mssql', 'sybase', 'clickhouse']) {
    assert.deepEqual(inferTarget('SELECT * FROM /* a /* b */ c */ orders', 0, 'sql', dialect), table('orders'), dialect);
    // A `;` inside it ends nothing.
    assert.deepEqual(inferTarget('/* a /* b */ ; */ SELECT id FROM orders', 0, 'sql', dialect), table('orders'), dialect);
    // Unclosed, it runs to the end.
    assert.equal(inferTarget('SELECT * FROM /* a /* b */ orders', 0, 'sql', dialect).target, null, dialect);
    const source = inferColumnSources('SELECT /* a /* b */ c */ id FROM orders', 0, dialect);
    assert.equal(source?.('id'), 'id', dialect);
  }
  // Elsewhere the first `*/` closes it.
  for (const dialect of ['mysql', 'oracle', 'sqlite', '']) {
    assert.deepEqual(inferTarget('SELECT * FROM /* a /* b */ orders', 0, 'sql', dialect), table('orders'), dialect);
    assert.equal(inferColumnSources('SELECT /* a /* b */ id FROM orders', 0, dialect)?.('id'), 'id', dialect);
  }
});

// MongoDB's compound `_id`: the cell shows relaxed JSON (an ObjectId as its
// hex), so the driver gives each row's exact key apart (`row_keys`), and the
// key takes that, never the cell's text.
const byId = { target: { kind: 'collection', schema: null, name: 'c' }, keyColumns: ['_id'], all: false, note: null, identity: [] };
const idCols = [{ name: '_id', type_name: '' }, { name: 'n', type_name: '' }];

test("a compound _id goes to the driver as the driver's exact key, not as the cell's text", () => {
  const doc = ['{"u":"65a1b2c3d4e5f60718293a4b","b":"x"}', 5];
  const exact = new Map([[doc, { _id: { u: { $oid: '65a1b2c3d4e5f60718293a4b' }, b: 'x' } }]]);
  const exactKeys = (row) => exact.get(row);
  assert.deepEqual(rowKey(idCols, doc, byId, '', '', exactKeys), [['_id', { u: { $oid: '65a1b2c3d4e5f60718293a4b' }, b: 'x' }]]);
  // Edits and deletes take the same key; a row without one, its cell.
  const plain = ['65a1b2c3d4e5f60718293a4b', 6];
  const changes = buildChanges(idCols, [doc, plain], { 0: { 1: 7 }, 1: { 1: 8 } }, byId, '', new Set(), '', undefined, exactKeys);
  assert.deepEqual(changes.map((c) => c.key), [[['_id', { u: { $oid: '65a1b2c3d4e5f60718293a4b' }, b: 'x' }]], [['_id', '65a1b2c3d4e5f60718293a4b']]]);
});

test('without exact keys the cell is the key: a string that reads like JSON stays a string', () => {
  for (const type_name of ['', 'string', 'object', 'object|string']) {
    assert.deepEqual(rowKey([{ name: '_id', type_name }], ['{"a":1}'], byId), [['_id', '{"a":1}']], type_name);
  }
  // A null entry, or one without the column: the cell.
  assert.deepEqual(rowKey(idCols, ['{"a":1}', 1], byId, '', '', () => null), [['_id', '{"a":1}']]);
  assert.deepEqual(rowKey(idCols, ['{"a":1}', 1], byId, '', '', () => ({ other: 1 })), [['_id', '{"a":1}']]);
});

test('an exact key with numeric field names is refused: JavaScript reordered them', () => {
  assert.deepEqual(keyCell('_id', 'x', { _id: { b: 1, 2: 3 } }), { reason: 'keyFieldOrder' });
  assert.deepEqual(keyCell('_id', 'x', { _id: { a: [{ 10: 1 }] } }), { reason: 'keyFieldOrder' });
  assert.throws(() => rowKey(idCols, ['x', 1], byId, '', '', () => ({ _id: { b: 1, 2: 3 } })), /core:gridEdit\.keyFieldOrder/);
  // A name that only starts with a digit keeps its place.
  assert.deepEqual(keyCell('_id', 'x', { _id: { b: 1, '2a': 3 } }), { value: { b: 1, '2a': 3 } });
});

test('ARRAY and OBJECT columns of other engines key by their text, as before', () => {
  // Snowflake: a table without a primary key keys by every column.
  const cols = [{ name: 'ID', type_name: 'NUMBER' }, { name: 'TAGS', type_name: 'ARRAY' }, { name: 'META', type_name: 'OBJECT' }, { name: 'A', type_name: 'array' }, { name: 'O', type_name: 'object' }];
  const row = [1, '[1,2,3]', '{"2":"x","b":1}', '[1]', '{"a":1}'];
  const all = { target: { kind: 'table', schema: 'PUBLIC', name: 'T' }, keyColumns: cols.map((c) => c.name), all: true, note: null, identity: [] };
  assert.deepEqual(rowKey(cols, row, all, 'snowflake'), [['ID', 1], ['TAGS', '[1,2,3]'], ['META', '{"2":"x","b":1}'], ['A', '[1]'], ['O', '{"a":1}']]);
  assert.equal(buildChanges(cols, [row], { 0: { 0: 2 } }, all, 'snowflake').length, 1);
});

// "Cargar desde archivo…" into a cell as bytes: the change says which
// values are bytes, so the driver doesn't guess from the text.
test('a file loaded as bytes is marked in the change; typed text is not', () => {
  const cols = [{ name: 'id', type_name: 'INTEGER' }, { name: 'b', type_name: '' }, { name: 't', type_name: '' }];
  const rows = [[1, '0xAB', 'x'], [2, null, 'y']];
  const edits = { 0: { 1: '0x', 2: '0x' }, 1: { 2: 'z' } };
  const loaded = new Map([[edits[0], new Set([1])]]);
  const changes = buildChanges(cols, rows, edits, byPk, 'sqlite', new Set(), '', (cells) => loaded.get(cells));
  assert.deepEqual(changes[0].binary, ['b']);
  assert.deepEqual(changes[0].set, [['b', '0x'], ['t', '0x']]);
  // Without bytes the change is as before: no `binary` at all.
  assert.ok(!('binary' in changes[1]));
  assert.ok(!('binary' in buildChanges(cols, rows, edits, byPk, 'sqlite')[0]));
});

test("a new row's loaded file is marked, row by row as the inserts go", () => {
  const cols = [{ name: 'id', type_name: 'INTEGER' }, { name: 'b', type_name: '' }];
  const added = [{ 0: 1, 1: '0x' }, {}, { 0: 2, 1: '0x' }];
  const loaded = new Map([[added[0], new Set([1])]]);
  assert.equal(buildInserts(cols, added).length, 2);
  assert.deepEqual(buildInsertBytes(cols, added, (cells) => loaded.get(cells)), [['b'], []]);
});

// A script with several results: each one edits the table (or collection)
// of the statement that produced it. Statement by statement, the result's
// place (`offset`) is its statement's. A batch, or a script the engine runs
// whole, maps its results to its queries only when every statement in it is
// a plain query or one known to return no rows, and the run had no error;
// anything else refuses editing rather than guessing.
const set = (offset, cols = 1) => ({ columns: Array.from({ length: cols }, (_, i) => ({ name: `c${i}`, type_name: '' })), offset, rows: [] });
const targetOf = (script, results, i, language, dialect = '', errors = [], mode = 'per_statement') => {
  const st = resultStatement(script, results, i, language, dialect, errors, mode);
  if ('reason' in st) return st.reason;
  const found = inferTarget(st.script, st.pos, language, dialect, st.anchored);
  return found.target?.name ?? found.reason;
};
const UNKNOWN = 'core:gridEdit.resultUnknown';
// Every result of a batch at `at`, `n` of them.
const batchSets = (n, at = 0) => Array.from({ length: n }, () => set(at));

test("two finds: each result edits its own find's collection", () => {
  const script = 'db.a.find({})\ndb.b.find({})';
  const results = [set(0), set(14)];
  assert.equal(targetOf(script, results, 0, 'json', '', [], 'whole'), 'a');
  assert.equal(targetOf(script, results, 1, 'json', '', [], 'whole'), 'b');
  // A statement before it that isn't a find: still its own.
  const mixed = 'db.a.insertOne({ _id: 1 })\ndb.b.find({})\ndb.a.find({})';
  const r = [set(0, 0), set(27), set(41)];
  assert.equal(targetOf(mixed, r, 1, 'json', '', [], 'whole'), 'b');
  assert.equal(targetOf(mixed, r, 2, 'json', '', [], 'whole'), 'a');
  // The result of an aggregate: no find at its place, not the next one's.
  const agg = 'db.a.aggregate([])\ndb.b.find({})';
  assert.equal(targetOf(agg, [set(0), set(19)], 0, 'json', '', [], 'whole'), 'core:gridEdit.notFind');
});

test('statement by statement: each result edits its own table, a failed one before included', () => {
  const script = 'SELECT * FROM a;\nSELECT * FROM b;';
  assert.equal(targetOf(script, [set(0), set(17)], 0, 'sql'), 'a');
  assert.equal(targetOf(script, [set(0), set(17)], 1, 'sql'), 'b');
  // The first one failed (no result): the only result is b's.
  const failed = 'SELECT * FROM a WHERE 1/0 = 1;\nSELECT * FROM b;';
  assert.equal(targetOf(failed, [set(31)], 0, 'sql', '', [{ offset: 0 }]), 'b');
  // A procedure's result at its place: no SELECT there, so no table.
  const exec = 'CALL p();\nSELECT * FROM b;';
  assert.equal(targetOf(exec, [set(0), set(10)], 0, 'sql'), 'core:gridEdit.queryNotFound');
  assert.equal(targetOf(exec, [set(0), set(10)], 1, 'sql'), 'b');
});

// A batch (SQL Server, SAP ASE, ODBC batches) or a script run whole without
// places (Snowflake, BigQuery): only the first result can be edited, and
// only when the first statement is a plain query. Nothing runs before it
// and a SELECT fires no trigger, so the first result set is its; whatever
// follows, glued or not, only adds later results, which are refused.
const batch = (script, results, i, dialect = 'mssql', errors = []) => targetOf(script, results, i, 'sql', dialect, errors, 'batches');
const whole = (script, results, i, dialect = 'snowflake', errors = []) => targetOf(script, results, i, 'sql', dialect, errors, 'whole');

test("a batch: its first result is its first query's, the others are refused", () => {
  assert.equal(batch('SELECT * FROM customers;', batchSets(1), 0), 'customers');
  assert.equal(batch('SELECT * FROM customers', batchSets(1), 0), 'customers');
  // Two in one batch: the first, not the second.
  const two = 'SELECT * FROM a; SELECT * FROM b;';
  assert.equal(batch(two, batchSets(2), 0), 'a');
  assert.equal(batch(two, batchSets(2), 1), UNKNOWN);
  // Separated by GO, each one starts its batch.
  const go = 'SELECT * FROM a\nGO\nSELECT * FROM b\nGO\n';
  assert.equal(batch(go, [set(0), set(19)], 0), 'a');
  assert.equal(batch(go, [set(0), set(19)], 1), 'b');
  // Glued after a first query: only later results, refused.
  const glued = 'SELECT * FROM customers\nSELECT * FROM products; SET NOEXEC ON; SELECT * FROM orders;';
  assert.equal(batch(glued, batchSets(3), 0), 'customers');
  assert.equal(batch(glued, batchSets(3), 1), UNKNOWN);
  assert.equal(batch(glued, batchSets(3), 2), UNKNOWN);
  // A run with an error: nothing.
  assert.equal(batch(two, batchSets(1), 0, 'mssql', [{ offset: 0 }]), UNKNOWN);
});

test('a batch whose first statement is not a plain query is refused whole', () => {
  const refused = [
    // Every round's probes.
    'SELECT * INTO #recent FROM orders; SELECT * FROM customers;',
    'DECLARE @n int; SET @n = 1; SELECT * FROM customers WHERE id = @n;',
    'SELECT @n = COUNT(*) FROM orders; SELECT id, name FROM products;',
    'DECLARE @n int; DECLARE c CURSOR FOR SELECT id FROM t; OPEN c; SELECT @n = COUNT(*) FROM orders; FETCH NEXT FROM c; SELECT id, name FROM products;',
    'DECLARE @x int = 0; SELECT @x += id FROM orders; SELECT * FROM customers\nSELECT * FROM products;',
    'DECLARE @n int = 1, @x int; SELECT TOP (@n) @x = id FROM orders; SELECT * INTO #t FROM customers\nSELECT * FROM products;',
    'SELECT TOP 5 @x = id FROM orders; SELECT * FROM customers;',
    'SELECT DISTINCT @x -= id FROM orders; SELECT * FROM customers;',
    'SELECT /* first */ @x = id FROM orders; SELECT * FROM customers;',
    'SELECT id, @x = name FROM orders; SELECT * FROM customers;',
    'SET NOCOUNT ON; SELECT * FROM customers;',
    'EXEC p; SELECT * FROM a;',
    'sp_who; SELECT * FROM a;',
    'UPDATE t SET n = 1 OUTPUT inserted.n; SELECT * FROM a;',
    'DROP TABLE IF EXISTS #t\nFETCH NEXT FROM c\nRETURN; SELECT id, name FROM orders;',
    "CREATE TABLE #t (id int, name nvarchar(10)) ON [PRIMARY]\nINSERT INTO #t OUTPUT inserted.id, inserted.name VALUES (1, 'x')\nRETURN; SELECT id, name FROM orders;",
    'BEGIN TRAN\nDBCC USEROPTIONS\nGOTO done; SELECT * FROM orders; done:',
  ];
  for (const script of refused) {
    const n = 3;
    for (let i = 0; i < n; i++) assert.equal(batch(script, batchSets(n), i), UNKNOWN, `${script} [${i}]`);
  }
});

test('scripts run whole without places: the same rule', () => {
  assert.equal(whole('SELECT * FROM customers;', [set(null)], 0), 'customers');
  assert.equal(whole('SELECT * FROM ds.a', [set(null)], 0, 'bigquery'), 'a');
  // Several statements: the engine may show only some results (BigQuery
  // shows only the last past 50 child jobs), so none says whose it is.
  const two = 'SELECT * FROM a; UPDATE c SET n = 1; SELECT * FROM b;';
  assert.equal(whole(two, [set(null), set(null, 0), set(null)], 0, 'bigquery'), UNKNOWN);
  assert.equal(whole(two, [set(null), set(null, 0), set(null)], 2, 'bigquery'), UNKNOWN);
  const loop = 'SELECT * FROM ds.a; FOR r IN (SELECT n FROM UNNEST(GENERATE_ARRAY(1,60)) AS n) DO INSERT INTO ds.log VALUES (r.n); END FOR; SELECT * FROM ds.b;';
  assert.equal(whole(loop, [set(null)], 0, 'bigquery'), UNKNOWN);
  for (const script of [
    'CALL get_rows(); SELECT * FROM orders WHERE id = 1/0;',
    'SET x = (SELECT COUNT(*) FROM orders); SELECT * FROM customers;',
    'LET x := 1; SELECT * FROM customers;',
    'DECLARE x INT64 DEFAULT 1; SELECT * FROM customers;',
    'BEGIN SELECT * FROM orders; END; SELECT * FROM customers;',
    'CREATE TABLE recent AS SELECT * FROM orders; SELECT * FROM customers;',
  ]) {
    assert.equal(whole(script, [set(null), set(null)], 0), UNKNOWN, script);
    assert.equal(whole(script, [set(null), set(null)], 1), UNKNOWN, script);
  }
  assert.equal(whole('SELECT * FROM a;', [set(null)], 0, 'snowflake', [{ offset: null }]), UNKNOWN);
});

test("a named result's tab: its statement's text, places relative to it", () => {
  // The tab holds one unit of the script (`script` = its text) and its
  // results, placed in that text: the same rule applies.
  assert.equal(batch('SELECT * FROM customers; SELECT * FROM orders;', batchSets(2), 0), 'customers');
  assert.equal(batch('SELECT * FROM customers; SELECT * FROM orders;', batchSets(2), 1), UNKNOWN);
  assert.equal(batch('FETCH NEXT FROM c; SELECT * FROM products;', batchSets(2), 1), UNKNOWN);
});

test("a batch's first query without a FROM of its own never takes a glued statement's table", () => {
  // `SELECT 1 AS id` glued to a statement with a FROM: that FROM isn't the
  // query's, and its key isn't one of the query's columns.
  for (const script of ['SELECT 1 AS id\nDELETE FROM customers WHERE id = 1', 'SELECT 1 AS id\nSELECT * FROM customers', 'SELECT 1 AS id\nFETCH NEXT FROM customers']) {
    const st = resultStatement(script, batchSets(1), 0, 'sql', 'mssql', [], 'batches');
    assert.ok(!('reason' in st) && st.firstOfBatch, script);
    assert.equal(keysFromStatement(st.script, st.pos, 'mssql', ['id']), false, script);
  }
  // A query's own columns, by name or `*`, are its key.
  assert.equal(keysFromStatement('SELECT id, name FROM customers\nFETCH NEXT FROM c', 0, 'mssql', ['id']), true);
  assert.equal(keysFromStatement('SELECT * FROM customers', 0, 'mssql', ['id']), true);
});

// Which table a query reads: a table-valued function or rows combined
// with others (APPLY, PIVOT, LATERAL…) aren't one table.
test('a function in FROM, APPLY, PIVOT and their kin are refused', () => {
  const refused = (sql) => inferTarget(sql, 0, 'sql', 'mssql').target;
  assert.equal(refused('SELECT * FROM f(1)'), null);
  assert.equal(refused('SELECT * FROM dbo.f (1) AS x'), null);
  assert.equal(refused('SELECT * FROM orders o CROSS APPLY (SELECT TOP 1 * FROM archive a WHERE a.id = o.id) y'), null);
  assert.equal(refused('SELECT * FROM orders o OUTER APPLY dbo.lines(o.id) l'), null);
  assert.equal(refused('SELECT * FROM sales PIVOT (SUM(n) FOR m IN ([1], [2])) p'), null);
  assert.equal(refused('SELECT * FROM sales UNPIVOT (n FOR m IN (a, b)) u'), null);
  assert.equal(inferTarget('SELECT * FROM orders o, LATERAL (SELECT 1) x', 0, 'sql', 'postgres').target, null);
  assert.equal(inferTarget('SELECT * FROM t MATCH_RECOGNIZE (PATTERN (a)) m', 0, 'sql', 'snowflake').target, null);
  // A plain table still is one.
  assert.equal(inferTarget('SELECT * FROM dbo.orders WITH (NOLOCK)', 0, 'sql', 'mssql').target?.name, 'orders');
});

// A name without its schema is the table only when one schema has it: the
// session's own default isn't known, and two schemas with that name could
// be either.
test('an unqualified name resolves only when one schema has it', async () => {
  const cols = [{ name: 'id', data_type: 'int', nullable: false, primary_key: true, auto_increment: false, default_value: null }];
  const conns = (objects) => ({
    findObject: async (_c, _d, schema, name) => objects.find((o) => o.name === name && (schema == null || o.schema === schema)) ?? null,
    objectsNamed: async (_c, _d, name) => objects.filter((o) => o.name.toLowerCase() === name.toLowerCase()),
    loadColumns: async () => cols,
    driverOf: () => ({ id: 'sqlserver', has_schemas: true }),
  });
  const orders = (schema) => ({ kind: 'table', schema, name: 'orders', parent: null });
  const bare = { kind: 'table', schema: null, name: 'orders' };
  try {
    globalThis.__conns = conns([orders('dbo'), orders('archive')]);
    assert.equal(await resolveEditing('c1', 'db', bare, ['id']), 'core:gridEdit.schemaAmbiguous {"name":"orders"}');
    // Written with its schema: that one.
    const qualified = await resolveEditing('c1', 'db', { ...bare, schema: 'archive' }, ['id']);
    assert.equal(qualified.target.schema, 'archive');
    globalThis.__conns = conns([orders('dbo')]);
    assert.equal((await resolveEditing('c1', 'db', bare, ['id'])).target.schema, 'dbo');
    // The lookup failed: not known, refused.
    globalThis.__conns = { ...conns([orders('dbo')]), objectsNamed: async () => null };
    assert.equal(typeof await resolveEditing('c1', 'db', bare, ['id']), 'string');
  } finally {
    delete globalThis.__conns;
  }
});
