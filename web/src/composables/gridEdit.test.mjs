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
const { buildChanges, buildInsertBytes, buildInserts, coerceNew, comparableType, inferColumnSources, inferTarget, keyCell, resolveEditing, rowKey, skippedKeyColumns } = await import('./gridEdit.ts');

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

// MongoDB's compound `_id`: the result types the column (`object`, with
// the other types its values have), and its cells are the documents' JSON
// text, which the key sends as the document itself.
const byId = { target: { kind: 'collection', schema: null, name: 'c' }, keyColumns: ['_id'], all: false, note: null, identity: [] };

test('a compound _id goes to the driver as the document, not as its text', () => {
  const cols = [{ name: '_id', type_name: 'object|objectId' }, { name: 'n', type_name: '' }];
  assert.deepEqual(rowKey(cols, ['{"a":1,"b":"x"}', 5], byId), [['_id', { a: 1, b: 'x' }]]);
  // Values JSON doesn't have come in Extended JSON and go as such.
  assert.deepEqual(rowKey(cols, ['{"u":{"$oid":"65a1b2c3d4e5f60718293a4b"},"d":{"$date":"2024-01-31T13:45:00Z"}}', 5], byId),
    [['_id', { u: { $oid: '65a1b2c3d4e5f60718293a4b' }, d: { $date: '2024-01-31T13:45:00Z' } }]]);
  // An ObjectId of the same column stays its hex text (the driver makes it an ObjectId).
  assert.deepEqual(rowKey(cols, ['65a1b2c3d4e5f60718293a4b', 5], byId), [['_id', '65a1b2c3d4e5f60718293a4b']]);
  // The field order is kept: MongoDB compares a document's fields in order.
  assert.deepEqual(Object.keys(rowKey(cols, ['{"b":"x","a":1}', 5], byId)[0][1]), ['b', 'a']);
  // Edits and deletes take the same key.
  const [ch] = buildChanges(cols, [['{"a":1,"b":"x"}', 5]], { 0: { 1: 6 } }, byId, '');
  assert.deepEqual(ch.key, [['_id', { a: 1, b: 'x' }]]);
});

test('a string _id that reads like JSON stays a string', () => {
  // No type, or a type without documents: as it is, never parsed from the text.
  for (const type_name of ['', 'string', 'objectId|string']) {
    assert.deepEqual(rowKey([{ name: '_id', type_name }], ['{"a":1}'], byId), [['_id', '{"a":1}']], type_name);
  }
  // Documents and strings in one column: a cell that reads like a document could be either.
  const mixed = [{ name: '_id', type_name: 'object|string' }];
  assert.deepEqual(keyCell(mixed[0], '{"a":1}'), { reason: 'keyAmbiguous' });
  assert.throws(() => rowKey(mixed, ['{"a":1}'], byId), /core:gridEdit\.keyAmbiguous/);
  // A plain string of that column can't be a document.
  assert.deepEqual(rowKey(mixed, ['abc'], byId), [['_id', 'abc']]);
});

test('a document with numeric field names is refused: JavaScript would reorder them', () => {
  const cols = [{ name: '_id', type_name: 'object' }];
  assert.deepEqual(keyCell(cols[0], '{"b":1,"2":3}'), { reason: 'keyFieldOrder' });
  assert.deepEqual(keyCell(cols[0], '{"a":[{"10":1}]}'), { reason: 'keyFieldOrder' });
  assert.throws(() => rowKey(cols, ['{"b":1,"2":3}'], byId), /core:gridEdit\.keyFieldOrder/);
  // A name that only starts with a digit keeps its place.
  assert.deepEqual(keyCell(cols[0], '{"b":1,"2a":3}'), { value: { b: 1, '2a': 3 } });
});

test('an array key goes as the array where the column has arrays', () => {
  assert.deepEqual(keyCell({ name: 'k', type_name: 'array' }, '[1,"x"]'), { value: [1, 'x'] });
  // A document's text in an array-only column, or the other way round, stays text.
  assert.deepEqual(keyCell({ name: 'k', type_name: 'array' }, '{"a":1}'), { value: '{"a":1}' });
  assert.deepEqual(keyCell({ name: 'k', type_name: 'object' }, '[1]'), { value: '[1]' });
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
