// Tests for a cell's address (cellSource.ts): the table, the row's key and
// the column the value viewer reads a cut value whole from, or why it can't.
// Run: `node --test src/composables/cellSource.test.mjs` from web/ (Node
// 23.6+ strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// cellSource.ts imports gridEdit.ts, whose siblings are imported without an
// extension (as Vite does): resolve them to the .ts files. The texts come
// back as their keys; the connections store is not used here.
register('data:text/javascript,' + encodeURIComponent(`
const stubs = {
  '../i18n': 'export const t = (k, o) => o ? k + " " + JSON.stringify(o) : k;',
  '../stores/connections': 'export const dbKey = () => ""; export const useConnectionsStore = () => ({});',
};
export async function resolve(spec, ctx, next) {
  if (stubs[spec]) return { url: 'data:text/javascript,' + encodeURIComponent(stubs[spec]), shortCircuit: true };
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { addressFor, cellAddress, isAddress, noAddressText, uniqueKey } = await import('./cellSource.ts');

const src = (over) => ({
  connectionId: 'c1',
  database: 'tienda',
  dialect: 'mysql',
  engine: 'MySQL',
  table: { kind: 'table', schema: null, name: 'clientes' },
  columnOf: (n) => n,
  keyColumns: null,
  noRead: null,
  binaryEdits: true,
  ...over,
});
const cols = (...names) => names.map((name) => ({ name, type_name: name === 'foto' ? 'longblob' : 'int' }));

test('the primary key gives the address', () => {
  const a = cellAddress(src({ keyColumns: ['id'] }), cols('id', 'foto'), [7, '0x00…'], 1);
  assert.deepEqual([a.key, a.column, a.table.name], [[['id', 7]], 'foto', 'clientes']);
  assert.deepEqual([a.connectionId, a.database, a.types], ['c1', 'tienda', cols('id', 'foto')]);
});

test('aliased columns read the table\'s names, case-insensitively', () => {
  const columnOf = (n) => ({ ID: 'Id', imagen: 'foto' })[n] ?? null;
  const a = cellAddress(src({ columnOf, keyColumns: ['id'] }), [{ name: 'ID', type_name: 'int' }, { name: 'imagen', type_name: 'blob' }], [3, '0x00…'], 1);
  assert.deepEqual([a.key, a.column], [[['id', 3]], 'foto']);
});

test('a NULL in a unique key gives no address', () => {
  assert.deepEqual(cellAddress(src({ keyColumns: ['email'] }), cols('email', 'foto'), [null, '0x00…'], 1), { reason: 'keyNull', column: 'email' });
});

test('a unique key counts only with every column in the result', () => {
  const t = { indexes: [{ name: 'u2', columns: ['a', 'b'], unique: true }, { name: 'u1', columns: ['c'], unique: true }, { name: 'i', columns: ['d'], unique: false }] };
  assert.deepEqual(uniqueKey(t, ['a', 'b', 'd']), ['a', 'b']);
  assert.deepEqual(uniqueKey(t, ['A', 'B', 'C']), ['c']);
  assert.equal(uniqueKey(t, ['a', 'd']), null);
  assert.equal(uniqueKey(undefined, ['a']), null);
  // Ties: the first declared. A partial unique index doesn't make rows unique.
  const ties = { indexes: [{ name: 'x', columns: ['p'], unique: true, filter: 'deleted = 0' }, { name: 'y', columns: ['q'], unique: true }, { name: 'z', columns: ['r'], unique: true }] };
  assert.deepEqual(uniqueKey(ties, ['p', 'q', 'r']), ['q']);
});

test('expressions, missing and binary keys, and engines without the read', () => {
  assert.deepEqual(cellAddress(src({ columnOf: (n) => (n === 'total' ? null : n), keyColumns: ['id'] }), cols('id', 'total'), [1, 'x'], 1), { reason: 'expression' });
  assert.deepEqual(cellAddress(src({ keyColumns: ['id'] }), cols('foto'), ['x'], 0), { reason: 'keyMissing', column: 'id' });
  assert.deepEqual(cellAddress(src({ keyColumns: ['b'] }), [{ name: 'b', type_name: 'blob' }, { name: 'x', type_name: 'text' }], ['0x00', 'y'], 1), { reason: 'keyNotComparable', column: 'b' });
  assert.deepEqual(cellAddress(src({ noRead: 'no' }), cols('id'), [1], 0), { reason: 'noRead' });
  assert.deepEqual(cellAddress(src({ table: null, keyColumns: ['id'] }), cols('id'), [1], 0), { reason: 'noRead' });
  assert.deepEqual(cellAddress(src({ keyColumns: null }), cols('id'), [1], 0), { reason: 'noKey' });
});

test('a new row or an edited cell has no address', () => {
  const s = src({ keyColumns: ['id'] });
  assert.deepEqual(addressFor(s, cols('id', 'foto'), [7, '0x00…'], 1, { added: true, edited: false }), { reason: 'newRow' });
  assert.deepEqual(addressFor(s, cols('id', 'foto'), [7, '0x00…'], 1, { added: false, edited: true }), { reason: 'edited' });
  assert.deepEqual(addressFor(s, cols('id', 'foto'), [7, '0x00…'], 1, { added: false, edited: false }).key, [['id', 7]]);
  // No source at all: the result's table isn't known.
  assert.deepEqual(addressFor(null, cols('id', 'foto'), [7, '0x00…'], 1, { added: false, edited: false }), { reason: 'noRead' });
});

test('why there is no address, in words', () => {
  const s = src({ keyColumns: ['id'] });
  assert.equal(noAddressText({ reason: 'keyNull', column: 'email' }, s), 'results:viewer.reasons.keyNull {"column":"email"}');
  assert.equal(noAddressText({ reason: 'edited' }, s), 'results:viewer.reasons.edited');
  assert.equal(noAddressText({ reason: 'noRead' }, src({ noRead: 'Redis no lee' })), 'Redis no lee');
  assert.equal(noAddressText({ reason: 'noRead' }, null), 'results:viewer.reasons.noTable');
  assert.equal(isAddress(cellAddress(s, cols('id', 'foto'), [7, 'x'], 1)), true);
  assert.equal(isAddress({ reason: 'noKey' }), false);
});

// MongoDB's compound `_id`: the viewer reads the cell by the document, never
// by its text; a string `_id` that reads like JSON stays a string.
test("a compound _id is the document the viewer reads by", () => {
  const mongo = src({ dialect: 'mongodb', engine: 'MongoDB', table: { kind: 'collection', schema: null, name: 'c' }, keyColumns: ['_id'] });
  const docs = [{ name: '_id', type_name: 'object' }, { name: 'txt', type_name: '' }];
  const a = cellAddress(mongo, docs, ['{"a":1,"b":"x"}', 'largo…'], 1);
  assert.deepEqual(a.key, [['_id', { a: 1, b: 'x' }]]);
  const strings = [{ name: '_id', type_name: '' }, { name: 'txt', type_name: '' }];
  assert.deepEqual(cellAddress(mongo, strings, ['{"a":1}', 'largo…'], 1).key, [['_id', '{"a":1}']]);
  const mixed = [{ name: '_id', type_name: 'string|object' }, { name: 'txt', type_name: '' }];
  const no = cellAddress(mongo, mixed, ['{"a":1}', 'largo…'], 1);
  assert.deepEqual(no, { reason: 'keyAmbiguous', column: '_id' });
  assert.equal(noAddressText(no, mongo), 'results:viewer.reasons.keyAmbiguous {"column":"_id"}');
  assert.deepEqual(cellAddress(mongo, docs, ['{"z":1,"1":2}', 'largo…'], 1), { reason: 'keyFieldOrder', column: '_id' });
});
