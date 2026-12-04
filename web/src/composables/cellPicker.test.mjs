// Tests for what the grid's cell editor offers (cellPicker.ts): a foreign
// key's rows with a label (composite keys fill every column), an enum's
// values and a SET's members, the list's keys and the debounced lookup
// search (stale replies dropped, one answer per text, none on engines
// without the lookup, only on demand where metadata is billed). Run:
// `node --test src/composables/cellPicker.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  cellHints, createLookupSearch, createRowsCache, filterOptions, isLabelType, labelColumn, lookupCacheKey, lookupFills, pickerKey,
  setSelected, setToggle, validatorEnums, VALIDATOR_DRIVERS,
} from './cellPicker.ts';

const col = (name, data_type, nullable, enum_values) => ({
  name, data_type, nullable, default_value: null, auto_increment: false, comment: null, options: {}, ...(enum_values ? { enum_values } : {}),
});
const table = (columns, extra = {}) => ({
  kind: 'table', schema: null, name: 't', columns, primary_key: null, foreign_keys: [], indexes: [], comment: null, options: {}, ...extra,
});
const ref = (name) => ({ kind: 'table', schema: null, name });
/** Lets resolved promises run their callbacks (the timers are mocked, setImmediate isn't). */
const flush = () => new Promise((r) => setImmediate(r));

// pedidos(id, cliente_id → clientes.id, region+sucursal → sucursales(region, num), estado enum, permisos set)
const clientes = table([col('id', 'int', false), col('nombre', 'varchar(80)', false)], { name: 'clientes', primary_key: { name: null, columns: ['id'] } });
const sucursales = table([col('region', 'varchar(10)', false), col('num', 'int', false), col('nombre', 'varchar(40)', true)],
  { name: 'sucursales', primary_key: { name: null, columns: ['region', 'num'] } });
const pedidos = table([
  col('id', 'int', false), col('cliente_id', 'int', true), col('region', 'varchar(10)', true), col('sucursal', 'int', true),
  col('estado', "enum('nuevo','pago')", false, ['nuevo', 'pago']), col('permisos', "set('r','w')", true, ['r', 'w']),
], { name: 'pedidos' });
const links = {
  parents: [
    { table: ref('clientes'), cols: [1], otherColumns: ['id'], name: 'fk_clientes' },
    { table: ref('sucursales'), cols: [3, 2], otherColumns: ['region', 'num'], name: 'fk_sucursales' },
  ],
  children: [],
};

test('label: an indexed text column first, then a NOT NULL one, then any text; the key as last resort', () => {
  const t = table([col('id', 'int', false), col('nota', 'text', true), col('nombre', 'varchar(80)', false), col('codigo', 'char(3)', true)],
    { indexes: [{ name: 'ix', columns: ['codigo'], unique: false }] });
  assert.equal(labelColumn(t, ['id'], 'postgres'), 'codigo');
  t.indexes = []; assert.equal(labelColumn(t, ['id'], 'postgres'), 'nombre');
  t.columns[2].nullable = true; assert.equal(labelColumn(t, ['id'], 'postgres'), 'nota');
  assert.equal(labelColumn(table([col('id', 'int', false)]), ['id'], 'postgres'), null);
  assert.equal(labelColumn(table([col('code', 'char(2)', false)]), ['code'], 'postgres'), 'code');
  assert.equal(labelColumn(table([col('id', 'int', false), col('memo', 'text', false)]), ['id'], 'mssql'), null);
  for (const [ty, d, ok] of [['nvarchar(max)', 'mssql', true], ['LowCardinality(String)', 'clickhouse', true], ['symbol', 'q', true],
    ['String', 'helixdb', true], ['jsonb', 'postgres', false], ["enum('a')", 'mysql', false], ['clob', 'oracle', false]]) assert.equal(isLabelType(ty, d), ok, ty);
});

test('hints: a foreign key column looks up, composite keys fill every column, enums and SET', () => {
  const args = { table: pedidos, columns: ['id', 'cliente_id', 'sucursal', 'region', 'estado', 'permisos'], source: (n) => n,
    links, parentOf: (l) => ({ clientes, sucursales })[l.table.name], dialect: 'mysql', billed: false };
  const h = cellHints(args);
  assert.deepEqual(Object.keys(h).map(Number), [1, 2, 3, 4, 5]);
  assert.deepEqual([h[1].kind, h[1].keyColumns, h[1].label], ['lookup', ['id'], 'nombre']);
  assert.equal(h[2].link, h[3].link); assert.deepEqual(h[2].keyColumns, ['region', 'num']);
  assert.deepEqual(h[4], { kind: 'enum', values: ['nuevo', 'pago'], multi: false });
  assert.deepEqual(h[5], { kind: 'enum', values: ['r', 'w'], multi: true });
  // link.cols = [3, 2] (region is result column 3, sucursal column 2), key in key order:
  assert.deepEqual(lookupFills(h[2].link, ['sur', 3]), [[3, 'sur'], [2, 3]]);
  assert.deepEqual(cellHints({ ...args, table: undefined, links: null }), {});
});

test('SET values toggle in declared order and drop unknown members', () => {
  assert.deepEqual(setSelected('w,r,x', ['r', 'w', 'd']), ['r', 'w']);
  assert.equal(setToggle('w', 'r', ['r', 'w', 'd']), 'r,w');
  assert.equal(setToggle('r,w', 'r', ['r', 'w', 'd']), 'w');
  assert.equal(setToggle('', 'd', ['r', 'w', 'd']), 'd');
});

test('options filter by case-insensitive contains; empty text shows all', () => {
  assert.deepEqual(filterOptions(['Nuevo', 'pago', 'anulado'], 'A', (o) => o), ['pago', 'anulado']);
  assert.equal(filterOptions(['a', 'b'], '', (o) => o).length, 2);
});

test('keys: Enter commits typed text unless an option is highlighted; SET toggles', () => {
  const k = (highlight, key, multi = false, count = 3) => pickerKey({ highlight, count, multi }, key);
  assert.deepEqual(k(null, 'Enter'), { highlight: null, action: 'commit' });
  assert.deepEqual(k(null, 'ArrowDown'), { highlight: 0, action: 'none' });
  assert.deepEqual(k(2, 'ArrowDown'), { highlight: 2, action: 'none' });
  assert.deepEqual(k(0, 'ArrowUp'), { highlight: null, action: 'none' });
  assert.deepEqual(k(1, 'Enter'), { highlight: 1, action: 'pick' });
  assert.deepEqual(k(1, 'Enter', true), { highlight: 1, action: 'toggle' });
  assert.deepEqual(k(1, 'Escape'), { highlight: null, action: 'cancel' });
  assert.deepEqual(k(1, 'ArrowDown', false, 0), { highlight: null, action: 'none' });
});

test('the lookup search waits, caches and drops stale replies', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const calls = [], resolve = {}, states = [];
  const s = createLookupSearch((q) => { calls.push(q); return new Promise((r) => { resolve[q] = r; }); }, (st) => states.push(st), { debounceMs: 300 });
  s.type('a'); s.type('ar'); t.mock.timers.tick(299); assert.deepEqual(calls, []);
  t.mock.timers.tick(1); assert.deepEqual(calls, ['ar']);
  s.type('arg'); t.mock.timers.tick(300); assert.deepEqual(calls, ['ar', 'arg']);
  resolve.arg([{ key: [1], label: 'Argentina' }]); await flush();
  resolve.ar([{ key: [9], label: 'Armenia' }]); await flush();
  assert.deepEqual(states.at(-1), { search: 'arg', rows: [{ key: [1], label: 'Argentina' }], loading: false, error: null, unsupported: false });
  s.type('ar'); t.mock.timers.tick(300); assert.deepEqual(calls, ['ar', 'arg']); // from the cache
  assert.deepEqual(states.at(-1).rows, [{ key: [9], label: 'Armenia' }]);
});

test('an engine without lookup hides the list; billed engines search only on demand', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const states = [];
  createLookupSearch(async () => null, (st) => states.push(st)).now(''); await flush();
  assert.equal(states.at(-1).unsupported, true);
  const calls = [];
  const b = createLookupSearch(async (q) => { calls.push(q); return []; }, () => {}, { billed: true });
  b.type('x'); t.mock.timers.tick(5000); assert.deepEqual(calls, []);
  b.now('x'); assert.deepEqual(calls, ['x']);
});

test('a failed read shows why; a disposed search reports nothing more', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const states = [];
  createLookupSearch(async () => { throw { kind: 'query', message: 'permiso denegado' }; }, (st) => states.push(st)).now(''); await flush();
  assert.deepEqual(states.at(-1), { search: '', rows: null, loading: false, error: 'permiso denegado', unsupported: false });
  const late = [];
  let done;
  const s = createLookupSearch(() => new Promise((r) => { done = r; }), (st) => late.push(st));
  s.now(''); const seen = late.length; s.dispose(); done([{ key: [1], label: 'x' }]); await flush();
  s.type('y'); t.mock.timers.tick(1000);
  assert.equal(late.length, seen);
});

test('a billed engine reads a table\'s first rows once while they are fresh', async () => {
  let clock = 0;
  const cache = createRowsCache(1000, () => clock);
  const rows = [{ key: [1], label: 'Ana' }];
  let reads = 0;
  const read = () => { reads++; return Promise.resolve(rows); };
  const k = lookupCacheKey('c1', 'db', ref('clientes'), ['id'], 'nombre');
  assert.deepEqual(await cache.get(k, read), rows);
  clock = 999;
  assert.deepEqual(await cache.get(k, read), rows);
  assert.equal(reads, 1, 'the second editor on the same table reads nothing');
  // Another label, table, database or connection is another read.
  await cache.get(lookupCacheKey('c1', 'db', ref('clientes'), ['id'], null), read);
  await cache.get(lookupCacheKey('c1', 'db2', ref('clientes'), ['id'], 'nombre'), read);
  await cache.get(lookupCacheKey('c2', 'db', ref('clientes'), ['id'], 'nombre'), read);
  assert.equal(reads, 4);
  // Stale: read again.
  clock = 1000;
  await cache.get(k, read);
  assert.equal(reads, 5);
  // A failure or "no lookup here" isn't kept.
  const k2 = lookupCacheKey('c1', 'db', ref('otra'), ['id'], null);
  await assert.rejects(cache.get(k2, () => Promise.reject(new Error('boom'))));
  assert.equal(await cache.get(k2, () => Promise.resolve(null)), null);
  assert.deepEqual(await cache.get(k2, read), rows);
  assert.equal(reads, 6);
  // Names can't run into each other.
  assert.notEqual(lookupCacheKey('a', 'b c', ref('t'), ['id'], null), lookupCacheKey('a b', 'c', ref('t'), ['id'], null));
});

test('MongoDB: enum values from the edited collection\'s validator only', () => {
  assert.ok(VALIDATOR_DRIVERS.has('mongodb') && VALIDATOR_DRIVERS.has('ferretdb') && VALIDATOR_DRIVERS.has('documentdb'));
  // What `get_definition` answers: the collection's listCollections entry.
  const def = JSON.stringify({
    name: 'pedidos', type: 'collection',
    options: { validator: { $jsonSchema: { bsonType: 'object', required: ['estado'], properties: {
      estado: { bsonType: 'string', enum: ['nuevo', "it's", 'a"b;c\\d'] },
      n: { enum: [1, 2] },
      vacio: { enum: [] },
      nombre: { bsonType: 'string' },
    } } } },
    indexes: [{ name: '_id_', key: { _id: 1 } }],
  });
  const t = validatorEnums(def, { kind: 'collection', schema: null, name: 'pedidos' });
  assert.equal(t.name, 'pedidos');
  assert.deepEqual(t.columns.map((c) => [c.name, c.enum_values]), [['estado', ['nuevo', "it's", 'a"b;c\\d']]]);
  const hints = cellHints({
    table: t, columns: ['_id', 'estado', 'n'], source: (n) => n, links: null, parentOf: () => undefined, dialect: '', billed: false,
  });
  assert.deepEqual(hints, { 1: { kind: 'enum', values: ['nuevo', "it's", 'a"b;c\\d'], multi: false } });
  // No validator, a view's pipeline text or something that isn't JSON: nothing to offer.
  assert.equal(validatorEnums(JSON.stringify({ name: 'x', options: {} }), ref('x')), null);
  assert.equal(validatorEnums('db.createView("v", "x", [])', ref('v')), null);
  assert.equal(validatorEnums(JSON.stringify({ options: { validator: { $jsonSchema: { properties: { n: { enum: [1] } } } } } }), ref('x')), null);
});
