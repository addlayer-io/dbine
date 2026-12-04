// Tests for the pivot table's data (pivot.ts): the request it sends to
// pivot_aggregate, the loaded rows grouped as the backend groups them, and
// the groups shaped into the table (sorting, the cut, "Otros", totals), its
// colour scale, its export sheet and its virtual window.
// Run: `node --test src/composables/pivot.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// pivot.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files.
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const {
  columnHeads, groupLoaded, pivotAutoRuns, pivotMode, pivotRequest, pivotSheet, scaleShade, shapePivot, windowRange,
} = await import('./pivot.ts');

const L = { nul: '(nulo)', others: 'Otros' };
const data = (groups, o = {}) => ({ groups, method: 'server', rows_scanned: null, rows_capped: false, groups_truncated: false, ...o });

test('avg is asked as a sum and a count, shared measures once', () => {
  const s = { rows: ['region'], columns: ['year'], values: [{ column: 'v', func: 'avg' }, { column: 'v', func: 'sum' }, { column: null, func: 'count' }], scale: false };
  assert.deepEqual(pivotRequest(s), {
    keys: ['region', 'year'],
    measures: [{ column: 'v', func: 'sum' }, { column: 'v', func: 'count' }, { column: null, func: 'count' }],
    slots: [[0, 1], [0], [2]],
  });
  assert.equal(pivotRequest({ ...s, values: [] }), null);
  assert.equal(pivotRequest({ ...s, columns: ['region'] }), null);
});

test('loaded rows group as the backend does', () => {
  const cols = [{ name: 'r', type_name: '' }, { name: 'v', type_name: '' }];
  const rows = [['b', 1], ['a', '4'], ['b', null], [10, 2], [9, 'x'], [null, 5], ['b', 3], [true, 1]];
  const req = { keys: ['r'], measures: [{ column: null, func: 'count' }, { column: 'v', func: 'count' }, { column: 'v', func: 'sum' }], slots: [] };
  const d = groupLoaded(cols, rows, req);
  assert.deepEqual(d.groups.map((g) => g.keys[0]), ['9', '10', 'a', 'b', 'true', null]);
  assert.deepEqual(d.groups.find((g) => g.keys[0] === 'b'), { keys: ['b'], n: 3, values: [3, 2, 4], numbers: [3, 2, 2] });
  assert.deepEqual(d.groups[0].values, [1, 1, null]); // "x" counts, sums nothing
  assert.deepEqual([d.method, d.rows_scanned, d.groups_truncated], ['loaded', 8, false]);
  assert.equal(groupLoaded(cols, rows, req, 2).groups_truncated, true);
});

test('averages_total_from_sums_and_counts', () => {
  const s = { rows: ['r'], columns: ['c'], values: [{ column: 'v', func: 'avg' }], scale: false };
  const req = pivotRequest(s);
  const t = shapePivot(s, req, data([{ keys: ['a', 'x'], n: 2, values: [30, 2] }, { keys: ['a', 'y'], n: 1, values: [60, 1] }, { keys: ['b', 'x'], n: 1, values: [null, 0] }]), L);
  assert.deepEqual([t.cells.get(0), t.cells.get(1)], [[15], [60]]);
  assert.deepEqual(t.rowTotals, [[30], [null]]);
  assert.deepEqual(t.colTotals, [[15], [60]]);
  assert.deepEqual(t.grand, [30]);
  assert.deepEqual(t.ranges, [{ min: 15, max: 60 }]);
});

test('min and max fold, NULL measures add nothing', () => {
  const s = { rows: ['r'], columns: [], values: [{ column: 'v', func: 'min' }, { column: 'v', func: 'max' }, { column: 'v', func: 'sum' }, { column: 'v', func: 'count' }], scale: false };
  const req = pivotRequest(s);
  const t = shapePivot(s, req, data([{ keys: ['a'], n: 2, values: [3, 9, 12, 2] }, { keys: ['b'], n: 1, values: [null, null, null, 0] }, { keys: ['c'], n: 1, values: [-4, -4, -4, 1] }]), L);
  assert.deepEqual(t.grand, [-4, 9, 8, 3]);
  assert.deepEqual(t.cells.get(1), [null, null, null, 0]);
});

test('columns_past_2000_fold_into_otros', () => {
  const s = { rows: [], columns: ['c'], values: [{ column: 'v', func: 'min' }, { column: 'v', func: 'max' }, { column: null, func: 'count' }], scale: false };
  const req = pivotRequest(s);
  const groups = Array.from({ length: 2000 }, (_, i) => ({ keys: [String(2000 - i)], n: 1, values: [i, i, 1] }));
  groups.push({ keys: ['Otros'], n: 2, values: [-5, 7, 2] }, { keys: ['abc'], n: 1, values: [3, 3, 1] }, { keys: [null], n: 4, values: [null, null, 4] });
  const t = shapePivot(s, req, data(groups), L);
  assert.equal(t.colKeys.length, 2001);
  assert.deepEqual([t.colKeys[0], t.colKeys[1999], t.colKeys[2000]], [['1'], ['2000'], ['Otros']]);
  assert.deepEqual([t.others, t.folded], [true, 3]);
  assert.deepEqual(t.cells.get(2000), [-5, 7, 7]);
  const few = shapePivot(s, req, data([{ keys: ['Otros'], n: 1, values: [1, 1, 1] }, { keys: [null], n: 1, values: [2, 2, 1] }]), L);
  assert.deepEqual([few.colKeys, few.others], [[['Otros'], ['(nulo)']], false]);
});

test('a_cut_drops_the_last_row_it_received', () => {
  const s = { rows: ['r'], columns: ['c'], values: [{ column: null, func: 'count' }], scale: false };
  const req = pivotRequest(s);
  const g = (r, c) => ({ keys: [r, c], n: 1, values: [1] });
  const t = shapePivot(s, req, data([g('b', 'x'), g('b', 'y'), g('a', 'x')], { groups_truncated: true }), L);
  assert.deepEqual([t.rowKeys, t.cut, t.grand], [[['b']], true, [2]]);
  const lone = shapePivot(s, req, data([g('a', 'x'), g('a', 'y')], { groups_truncated: true }), L);
  assert.deepEqual([lone.rowKeys, lone.cut], [[['a']], true]);
});

test('the_pivot_reads_the_whole_result_or_says_partial', () => {
  const conn = { connectionId: 'c', database: 'd', sql: 'select 1' };
  assert.equal(pivotMode({ rows: [1, 2], total_rows: 2, truncated: false }, conn), 'loaded');
  assert.equal(pivotMode({ rows: [1, 2], total_rows: 9, truncated: true }, conn), 'whole');
  assert.equal(pivotMode({ rows: [1, 2], total_rows: 9, truncated: false }, conn), 'whole');
  assert.equal(pivotMode({ rows: [1, 2], total_rows: 9, truncated: true }, null), 'partial');
  assert.equal(pivotMode({ rows: [1, 2], total_rows: 2, truncated: false }, null), 'loaded');
  assert.deepEqual([pivotAutoRuns(conn), pivotAutoRuns({ ...conn, notebookTab: 't' }), pivotAutoRuns(null)], [false, true, false]);
});

test('the colour scale, the sheet and the window', () => {
  assert.deepEqual([scaleShade(5, { min: 0, max: 10 }), scaleShade(null, { min: 0, max: 1 }), scaleShade(3, { min: 3, max: 3 }), scaleShade(1, null)], [0.5, null, 0.5, null]);
  const s = { rows: ['r'], columns: ['c'], values: [{ column: 'v', func: 'sum' }], scale: false };
  const t = shapePivot(s, pivotRequest(s), data([{ keys: ['a', 'x'], n: 1, values: [10] }, { keys: ['a', 'y'], n: 1, values: [5] }, { keys: ['b', 'x'], n: 1, values: [1] }]), L);
  const sheet = pivotSheet(t, s, { total: 'Total', value: (v) => `${v.func}(${v.column})` });
  assert.deepEqual(sheet.columns.map((c) => [c.name, c.type_name]), [['r', 'text'], ['x', 'double'], ['y', 'double'], ['Total', 'double']]);
  assert.deepEqual(sheet.rows, [['a', 10, 5, 15], ['b', 1, null, 1], ['Total', 11, 5, 16]]);
  const two = { ...s, values: [...s.values, { column: null, func: 'count' }] };
  const names = pivotSheet(shapePivot(two, pivotRequest(two), data([{ keys: ['a', 'x'], n: 1, values: [10, 1] }]), L), two, { total: 'Total', value: (v) => `${v.func}(${v.column})` }).columns.map((c) => c.name);
  assert.deepEqual(names, ['r', 'x · sum(v)', 'x · count(null)', 'Total · sum(v)', 'Total · count(null)']);
  assert.deepEqual([windowRange(0, 100, 20, 1000), windowRange(500, 100, 20, 1000), windowRange(0, 100, 20, 3)], [{ from: 0, to: 9 }, { from: 21, to: 34 }, { from: 0, to: 3 }]);
});

test('column heads blank a label repeated under the same parent', () => {
  const value = (v) => `${v.func}(${v.column})`;
  const s = { rows: ['r'], columns: ['y', 'z'], values: [{ column: 'v', func: 'sum' }], scale: false };
  const g = (y, z) => ({ keys: ['a', y, z], n: 1, values: [1] });
  const t = shapePivot(s, pivotRequest(s), data([g('2024', 'n'), g('2024', 's'), g('2025', 'n')]), L);
  assert.deepEqual(columnHeads(t, s, { total: 'Total', value }), [['2024', '', '2025', 'Total'], ['n', 's', 'n', '']]);
  const one = { rows: ['r'], columns: [], values: [{ column: 'v', func: 'sum' }, { column: null, func: 'count' }], scale: false };
  const t1 = shapePivot(one, pivotRequest(one), data([{ keys: ['a'], n: 1, values: [1, 1] }]), L);
  assert.deepEqual(columnHeads(t1, one, { total: 'Total', value }), [['sum(v)', 'count(null)']]);
});

test('the colour scale leaves out the "Otros" column and the totals', () => {
  const s = { rows: ['r'], columns: ['c'], values: [{ column: 'v', func: 'sum' }], scale: true };
  const groups = Array.from({ length: 2000 }, (_, i) => ({ keys: ['a', String(i)], n: 1, values: [i % 10] }));
  groups.push({ keys: ['a', 'zz'], n: 1, values: [1_000_000] });
  const t = shapePivot(s, pivotRequest(s), data(groups), L);
  assert.equal(t.others, true);
  assert.deepEqual(t.ranges, [{ min: 0, max: 9 }]);
});

test('a cut says how many groups it read', () => {
  const s = { rows: ['r'], columns: ['c'], values: [{ column: null, func: 'count' }], scale: false };
  const g = (r, c) => ({ keys: [r, c], n: 1, values: [1] });
  const cut = shapePivot(s, pivotRequest(s), data([g('a', 'x'), g('a', 'y'), g('b', 'x')], { groups_truncated: true }), L);
  assert.equal(cut.cap, 3);
  assert.equal(shapePivot(s, pivotRequest(s), data([g('a', 'x')]), L).cap, 0);
});

test('groups dropped past the memory cap leave no totals', () => {
  const s = { rows: ['r'], columns: ['c'], values: [{ column: 'v', func: 'sum' }], scale: false };
  const req = pivotRequest(s);
  // Arrival order: (a, y), then many b groups; (a, x) came past the cap and was dropped.
  const groups = [{ keys: ['a', 'y'], n: 1, values: [1] }, { keys: ['b', '0'], n: 1, values: [1] }];
  const t = shapePivot(s, req, data(groups, { method: 'client', groups_dropped: true }), L);
  assert.deepEqual([t.totals, t.dropped, t.cut], [false, true, false]);
  assert.deepEqual(t.rowKeys, [['a'], ['b']]);
  const value = (v) => `${v.func}(${v.column})`;
  const sheet = pivotSheet(t, s, { total: 'Total', value });
  assert.deepEqual(sheet.columns.map((c) => c.name), ['r', '0', 'y']);
  assert.deepEqual(sheet.rows, [['a', null, 1], ['b', 1, null]]);
  assert.deepEqual(columnHeads(t, s, { total: 'Total', value }), [['0', 'y']]);
  // A plain cut keeps its totals.
  const cut = shapePivot(s, req, data(groups, { groups_truncated: true }), L);
  assert.deepEqual([cut.totals, cut.dropped], [true, false]);
});

test('an average divides by the numeric cells only, as the chart does', () => {
  const s = { rows: ['r'], columns: [], values: [{ column: 'v', func: 'avg' }, { column: 'v', func: 'count' }], scale: false };
  const req = pivotRequest(s);
  const cols = [{ name: 'r', type_name: '' }, { name: 'v', type_name: '' }];
  const d = groupLoaded(cols, [['a', 10], ['a', 'n/a'], ['b', 4], ['b', 8], ['b', null]], req);
  const t = shapePivot(s, req, d, L);
  // avg(a) = 10 (not 5); "Cantidad de v" still counts every non-null cell.
  assert.deepEqual([t.cells.get(0), t.cells.get(1)], [[10, 2], [6, 2]]);
  assert.deepEqual(t.grand, [22 / 3, 4]);
  // The server's groups carry no numeric counts: COUNT(v) divides there.
  const server = shapePivot(s, req, data([{ keys: ['a'], n: 2, values: [30, 3] }]), L);
  assert.deepEqual(server.cells.get(0), [10, 3]);
});
