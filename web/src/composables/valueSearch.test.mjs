// Tests for "Buscar en la base › Datos": the form's args, the grouping, the
// filters a click opens the table with, and the marked value. Run: `node
// --test src/composables/valueSearch.test.mjs` from web/. Not part of the
// app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { DEFAULT_FORM, groupHits, hitFilters, markValue, readyToSearch, searchArgs, startSearch, statusNotes } from './valueSearch.ts';

const t1 = { kind: 'table', schema: 'public', name: 'clients' };
const t2 = { kind: 'table', schema: 'sales', name: 'orders' };
const hit = (table, column, o = {}) => ({ table, column, kind: 'text', value: 'Acme Corp', whole: true, key: [], ...o });

test('groups keep the order tables were found', () => {
  const groups = groupHits([hit(t2, 'note'), hit(t1, 'name'), hit(t2, 'ref')], [{ ...t1 }]);
  assert.deepEqual(groups.map((g) => [g.table.name, g.hits.length, g.capped]), [['orders', 2, false], ['clients', 1, true]]);
  assert.deepEqual(groups[0].hits.map((h) => h.column), ['note', 'ref']);
});

test('a whole text value filters by equality', () => {
  const f = hitFilters({ table: t1, column: 'name', kind: 'text', value: 'Acme Corp', whole: true, key: [] }, { value: 'acme', mode: 'contains' });
  assert.deepEqual(f, [{ column: 'name', op: 'eq', values: ['Acme Corp'] }]);
});

test('a number filters by its number', () => {
  const f = hitFilters({ table: t1, column: 'qty', kind: 'number', value: '1420', whole: true, key: [] }, { value: '42', mode: 'contains' });
  assert.deepEqual(f, [{ column: 'qty', op: 'eq', values: [1420] }]);
});

test('a number JavaScript cannot hold exactly is not compared as a rounded one', () => {
  const big = { table: t1, column: 'id', kind: 'number', value: '9007199254740993', whole: true, key: [] };
  assert.deepEqual(hitFilters(big, { value: '9007199254740993', mode: 'exact' }), [{ column: 'id', op: 'eq', values: ['9007199254740993'] }]);
  assert.deepEqual(hitFilters({ ...big, key: [{ column: 'pk', value: 3 }] }, { value: '900719925474099', mode: 'contains' }), [{ column: 'pk', op: 'eq', values: [3] }]);
});

test('a cut value filters by the searched text with the mode', () => {
  const f = hitFilters({ table: t1, column: 'name', kind: 'text', value: 'Acme…', whole: false, key: [] }, { value: 'acme', mode: 'starts_with' });
  assert.deepEqual(f, [{ column: 'name', op: 'starts_with', values: ['acme'] }]);
  const exact = hitFilters({ table: t1, column: 'name', kind: 'text', value: 'x…', whole: false, key: [] }, { value: ' acme ', mode: 'exact' });
  assert.deepEqual(exact, [{ column: 'name', op: 'eq', values: ['acme'] }]);
});

test('json and dates use the row key when there is one', () => {
  const json = hitFilters({ table: t1, column: 'doc', kind: 'json', value: '{"a":"Acme"}', whole: true, key: [{ column: 'id', value: 7 }] }, { value: 'acme', mode: 'contains' });
  assert.deepEqual(json, [{ column: 'id', op: 'eq', values: [7] }]);
  const date = hitFilters({ table: t1, column: 'born', kind: 'date', value: '2024-01-05', whole: true, key: [{ column: 'a', value: 1 }, { column: 'b', value: 'x' }] }, { value: '2024-01-05', mode: 'exact' });
  assert.deepEqual(date, [{ column: 'a', op: 'eq', values: [1] }, { column: 'b', op: 'eq', values: ['x'] }]);
});

test('json without a key is searched as contains, whatever the mode', () => {
  const f = hitFilters({ table: t1, column: 'doc', kind: 'json', value: '{"a":"Acme"}', whole: true, key: [] }, { value: 'Acme', mode: 'exact' });
  assert.deepEqual(f, [{ column: 'doc', op: 'contains', values: ['Acme'] }]);
});

test('a key-value hit opens the key', () => {
  assert.equal(hitFilters({ table: { kind: 'key', schema: null, name: 'user:1' }, column: '', kind: 'text', value: 'acme', whole: true, key: [] }, { value: 'acme', mode: 'contains' }), null);
});

test('marks are escaped', () => {
  assert.equal(markValue('<b>Acme</b>', { value: 'acme', mode: 'contains', caseSensitive: false }), '&lt;b&gt;<mark>Acme</mark>&lt;/b&gt;');
});

test('marks follow the mode and the case', () => {
  const f = (mode, caseSensitive = false) => ({ value: 'ab', mode, caseSensitive });
  assert.equal(markValue('ab-AB-ab', f('contains')), '<mark>ab</mark>-<mark>AB</mark>-<mark>ab</mark>');
  assert.equal(markValue('ab-AB-ab', f('contains', true)), '<mark>ab</mark>-AB-<mark>ab</mark>');
  assert.equal(markValue('AB-ab', f('starts_with')), '<mark>AB</mark>-ab');
  assert.equal(markValue('xab', f('starts_with')), 'xab');
  assert.equal(markValue('AB', f('exact')), '<mark>AB</mark>');
  assert.equal(markValue('AB', f('exact', true)), 'AB');
  assert.equal(markValue('abc', f('exact')), 'abc');
  assert.equal(markValue('50% off', { value: '%', mode: 'contains', caseSensitive: false }), '50<mark>%</mark> off');
  assert.equal(markValue('a.b', { value: '   ', mode: 'contains', caseSensitive: false }), 'a.b');
});

test('searchArgs clamps and trims', () => {
  const a = searchArgs({ ...DEFAULT_FORM, value: '  x ', maxPerTable: 5000, timeLimitS: 0 }, 'c1', 'db', 's1');
  assert.equal(a.value, 'x');
  assert.equal(a.max_per_table, 1000);
  assert.equal(a.table_time_limit_s, 30);
  assert.deepEqual({ connection_id: a.connection_id, database: a.database, search_id: a.search_id }, { connection_id: 'c1', database: 'db', search_id: 's1' });
  const b = searchArgs({ ...DEFAULT_FORM, value: 'x', maxPerTable: NaN, timeLimitS: 9999, tableFilter: ' cli ', keyPattern: ' user:* ' }, 'c1', 'db', 's1');
  assert.equal(b.max_per_table, 100);
  assert.equal(b.table_time_limit_s, 600);
  assert.equal(b.table_filter, 'cli');
  assert.equal(b.key_pattern, 'user:*');
});

test('the default form searches every kind, containing, ignoring case', () => {
  assert.equal(DEFAULT_FORM.mode, 'contains');
  assert.equal(DEFAULT_FORM.caseSensitive, false);
  assert.deepEqual(DEFAULT_FORM.kinds, ['text', 'number', 'date', 'uuid', 'json']);
  assert.equal(DEFAULT_FORM.maxPerTable, 100);
  assert.equal(DEFAULT_FORM.timeLimitS, 30);
  const a = searchArgs({ ...DEFAULT_FORM, value: 'x' }, 'c1', 'db', 's1');
  assert.deepEqual([a.mode, a.case_sensitive, a.kinds, a.schemas], ['contains', false, ['text', 'number', 'date', 'uuid', 'json'], []]);
});

test('a date without a key opens on the searched day, minute or second', () => {
  const born = (value) => ({ table: t1, column: 'born', kind: 'date', value, whole: true, key: [] });
  // Exact `10:15` found `10:15:30`: equality on the searched text finds nothing.
  assert.deepEqual(hitFilters(born('2024-01-05 10:15:30'), { value: '2024-01-05 10:15', mode: 'exact' }), [
    { column: 'born', op: 'ge', values: ['2024-01-05 10:15:00'] },
    { column: 'born', op: 'lt', values: ['2024-01-05 10:16:00'] },
  ]);
  assert.deepEqual(hitFilters(born('2024-02-29T08:00:00Z'), { value: '2024-02-29', mode: 'contains' }), [
    { column: 'born', op: 'ge', values: ['2024-02-29'] },
    { column: 'born', op: 'lt', values: ['2024-03-01'] },
  ]);
  assert.deepEqual(hitFilters(born('2024-12-31 23:59:59.25'), { value: '2024-12-31T23:59:59.250', mode: 'exact' }), [
    { column: 'born', op: 'ge', values: ['2024-12-31 23:59:59'] },
    { column: 'born', op: 'lt', values: ['2025-01-01 00:00:00'] },
  ]);
  // With a key, the row.
  assert.deepEqual(hitFilters({ ...born('2024-01-05'), key: [{ column: 'id', value: 7 }] }, { value: '2024-01-05', mode: 'exact' }), [{ column: 'id', op: 'eq', values: [7] }]);
});

test('a key-value search that stopped early says so', () => {
  const keyspace = { kind: 'key', schema: null, name: 'user:*' };
  const r = { cancelled: false, truncated: false, skipped: [], capped: [keyspace] };
  assert.deepEqual(statusNotes(r, true), ['search:keysCapped']);
  // Tables show their own `100+`.
  assert.deepEqual(statusNotes({ ...r, capped: [t1] }, false), []);
  assert.deepEqual(statusNotes({ cancelled: true, truncated: true, skipped: [{}, {}], capped: [] }, false), [
    'search:cancelled', 'search:valuesTruncated', 'search:skipped',
  ]);
});

test('a search whose panel closed while it was being prepared does not start', async () => {
  let alive = true;
  const checks = [async () => true, async () => { alive = false; return true; }];
  assert.equal(await readyToSearch(checks, () => alive), false);
  alive = true;
  assert.equal(await readyToSearch([async () => true], () => alive), true);
  assert.equal(await readyToSearch([async () => false, async () => assert.fail('asked again')], () => alive), false);
});

test('a cancel or a closed tab while the listener attaches keeps the search from starting', async () => {
  let wanted = true;
  let ran = 0;
  // The cancel arrives while the listener attaches: the backend hasn't
  // registered the search yet, so only not starting it stops it.
  const r = await startSearch(async () => { wanted = false; }, async () => { ran += 1; return 'result'; }, () => wanted);
  assert.equal(r, null);
  assert.equal(ran, 0);
  wanted = true;
  assert.equal(await startSearch(async () => {}, async () => 'result', () => wanted), 'result');
});
