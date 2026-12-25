// Tests for find and replace in the result grid (gridReplace.ts, with the
// search options of gridSearch.ts): matching and JavaScript substitutions,
// which cells are skipped and why, the scopes, a pass over a whole result
// far past the display cap, and the replacements as pending edits (undo
// included). Run: `node --test src/composables/gridReplace.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// The modules import their siblings without an extension (as Vite does).
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { compileSearch, matcher, emptyHits, scan, rowColumns, rowsWithColumn, searchRows } = await import('./gridSearch.ts');
const {
  columnPlan, validFor, replacer, replaceText, replaceCell, runReplace, applyChanges, undoChanges, remapRows, areaSize,
} = await import('./gridReplace.ts');

const rx = (text, o = {}) => compileSearch({ text, caseSensitive: false, ...o }).re;
const rep = (text, find, replacement, o = {}) => replaceText(text, replacer(rx(find, o), replacement, !!o.regex));

// -- matching ------------------------------------------------------------------------------------

test('literal search: special characters are plain text, case as asked', () => {
  assert.ok(rx('a.b').test('xa.by'));
  assert.ok(!rx('a.b').test('axb'));
  assert.ok(rx('ABC').test('xabcx'));
  assert.ok(!rx('ABC', { caseSensitive: true }).test('xabcx'));
});

test('whole cell: only a cell whose whole text matches', () => {
  assert.ok(rx('activo', { wholeCell: true }).test('Activo'));
  assert.ok(!rx('activo', { wholeCell: true }).test('inactivo'));
  assert.ok(rx('a|b', { regex: true, wholeCell: true }).test('b'));
  assert.ok(!rx('a|b', { regex: true, wholeCell: true }).test('ab'));
});

test('a regular expression that does not compile says why and matches nothing', () => {
  const c = compileSearch({ text: '(abc', caseSensitive: false, regex: true });
  assert.equal(c.re, null);
  assert.ok(c.error);
  assert.equal(matcher({ text: '(abc', caseSensitive: false, regex: true }), null);
  // Escapes the Unicode mode refuses still work, as JavaScript takes them.
  assert.ok(rx('a\\-b', { regex: true }).test('a-b'));
});

// -- substitutions (JavaScript semantics) ---------------------------------------------------------

test('regular expression: $1…$n, $<name>, $& and $$', () => {
  assert.equal(rep('john smith', '(\\w+) (\\w+)', '$2, $1', { regex: true }), 'smith, john');
  assert.equal(rep('2024-12-31', '(?<y>\\d+)-(?<m>\\d+)-(?<d>\\d+)', '$<d>/$<m>/$<y>', { regex: true }), '31/12/2024');
  assert.equal(rep('price 10', '\\d+', '[$&]', { regex: true }), 'price [10]');
  assert.equal(rep('price 10', '\\d+', '$$$&', { regex: true }), 'price $10');
  // Every match in the cell, not only the first.
  assert.equal(rep('a-b-c', '-', '+', { regex: true }), 'a+b+c');
});

test('literal replace: the replacement is taken as it is, every match, case-insensitive', () => {
  assert.equal(rep('Cost: 5 USD, usd', 'usd', '$&$1'), 'Cost: 5 $&$1, $&$1');
  assert.equal(rep('a.b.c', '.', '/'), 'a/b/c');
});

// -- which cells are text -------------------------------------------------------------------------

test('only text columns are replaced; the others are skipped with their reason', () => {
  assert.equal(columnPlan({ name: 'n', type_name: 'varchar' }).kind, 'text');
  assert.equal(columnPlan({ name: 'n', type_name: 'nvarchar(50)' }).max, 50);
  assert.equal(columnPlan({ name: 'n', type_name: 'text' }).max, null);
  assert.deepEqual(columnPlan({ name: 'n', type_name: 'int4' }), { kind: 'skip', reason: 'type' });
  assert.deepEqual(columnPlan({ name: 'n', type_name: 'timestamp' }), { kind: 'skip', reason: 'type' });
  assert.deepEqual(columnPlan({ name: 'n', type_name: 'bytea' }), { kind: 'skip', reason: 'binary' });
  assert.deepEqual(columnPlan({ name: 'n', type_name: '_text' }), { kind: 'skip', reason: 'type' });
  assert.deepEqual(columnPlan({ name: 'n', type_name: 'Array(String)' }), { kind: 'skip', reason: 'type' });
  assert.deepEqual(columnPlan({ name: 'n', type_name: 'vector(3)' }), { kind: 'skip', reason: 'type' });
  assert.deepEqual(columnPlan({ name: 'n', type_name: 'varchar' }, { readOnly: true }), { kind: 'skip', reason: 'readOnly' });
  assert.equal(columnPlan({ name: 'n', type_name: 'uuid' }).check, 'uuid');
  assert.equal(columnPlan({ name: 'n', type_name: 'jsonb' }).check, 'json');
  assert.equal(columnPlan({ name: 'n', type_name: '' }).typeless, true);
});

test('NULL, numbers, binary and cut values are skipped, each with its reason', () => {
  const text = columnPlan({ name: 'n', type_name: 'varchar' });
  const typeless = columnPlan({ name: 'n', type_name: '' });
  const r = replacer(rx('1'), 'x', false);
  assert.equal(replaceCell(null, text, r, 'varchar'), null, 'NULL is not text and does not match');
  assert.deepEqual(replaceCell(null, text, replacer(rx('^$', { regex: true }), 'x', true), 'varchar'), { skip: 'null' });
  assert.deepEqual(replaceCell(12, typeless, r, ''), { skip: 'type' });
  assert.deepEqual(replaceCell('0x01FF', columnPlan({ name: 'n', type_name: 'blob' }), r, 'blob'), { skip: 'binary' });
  const cut = 'x'.repeat(70000) + '1…';
  assert.deepEqual(replaceCell(cut, text, r, 'varchar'), { skip: 'cut' });
  assert.deepEqual(replaceCell('a1', text, r, 'varchar'), { value: 'ax' });
});

test('a replacement that makes the value invalid for its column is not applied', () => {
  const uuid = columnPlan({ name: 'id', type_name: 'uuid' });
  const id = '0f8fad5b-d9cb-469f-a165-70867728950e';
  assert.deepEqual(replaceCell(id, uuid, replacer(rx('0f8f'), '1a2b', false), 'uuid'), { value: '1a2bad5b-d9cb-469f-a165-70867728950e' });
  assert.deepEqual(replaceCell(id, uuid, replacer(rx('-'), '_', false), 'uuid'), { skip: 'invalid' });
  const json = columnPlan({ name: 'j', type_name: 'json' });
  assert.deepEqual(replaceCell('{"a":"x"}', json, replacer(rx('x'), 'y', false), 'json'), { value: '{"a":"y"}' });
  assert.deepEqual(replaceCell('{"a":"x"}', json, replacer(rx('"x"'), 'x', false), 'json'), { skip: 'invalid' });
  // A typeless document field stays JSON.
  const doc = columnPlan({ name: 'd', type_name: '' });
  assert.deepEqual(replaceCell('{"a":1}', doc, replacer(rx('}'), '', false), ''), { skip: 'invalid' });
  // Lengths and enum values.
  const short = columnPlan({ name: 's', type_name: 'varchar(5)' });
  assert.deepEqual(replaceCell('abc', short, replacer(rx('c'), 'cdef', false), 'varchar(5)'), { skip: 'invalid' });
  assert.deepEqual(replaceCell('abc', short, replacer(rx('c'), 'cd', false), 'varchar(5)'), { value: 'abcd' });
  const en = columnPlan({ name: 'e', type_name: 'enum' }, { values: ['activo', 'inactivo'] });
  assert.deepEqual(replaceCell('activo', en, replacer(rx('activo', { wholeCell: true }), 'inactivo', false), 'enum'), { value: 'inactivo' });
  assert.deepEqual(replaceCell('activo', en, replacer(rx('activo'), 'baja', false), 'enum'), { skip: 'invalid' });
  assert.ok(validFor('a,b', columnPlan({ name: 's', type_name: 'set' }, { values: ['a', 'b'], multi: true })) === false, 'a SET type name alone is not text');
});

// -- the pass over a result ------------------------------------------------------------------------

const columns = [
  { name: 'id', type_name: 'int' },
  { name: 'email', type_name: 'varchar' },
  { name: 'note', type_name: 'text' },
  { name: 'photo', type_name: 'blob' },
];
const plans = columns.map((c) => columnPlan(c));
const types = columns.map((c) => c.type_name);

function pass(rows, find, replacement, o = {}) {
  return {
    rows, edits: o.edits ?? {}, deleted: o.deleted ?? new Set(), plans, types,
    replacer: replacer(rx(find, o), replacement, !!o.regex),
    areas: o.areas ?? [{ from: 0, to: rows.length - 1, cols: [0, 1, 2, 3] }],
  };
}

test('replace all covers every row of the result, far past the 5,000 shown, in slices', async () => {
  const n = 120_000;
  const rows = Array.from({ length: n }, (_, i) => [i, `user${i}@old.example`, i % 3 ? 'old note' : null, '0xFF']);
  let slices = 0;
  const res = await runReplace(pass(rows, '@old.', '@new.'), { collect: true, sliceMs: 2, onProgress: () => { slices++; } });
  assert.equal(res.tally.changed, n);
  assert.equal(res.tally.rows, n);
  assert.equal(res.changes.length, n);
  assert.deepEqual(res.changes.at(-1), { r: n - 1, c: 1, value: `user${n - 1}@new.example` });
  assert.ok(slices > 2, 'the window got its turns');
});

test('the count says how many were skipped and why', async () => {
  const rows = [
    [1, 'a 1', '1', '0x01'],
    [12, 'b', null, '0x02'],
    [3, 'c', 'x1', null],
  ];
  const res = await runReplace(pass(rows, '1', 'one', { deleted: new Set([2]) }), { collect: true });
  // id 1 and 12 (numbers), "a 1" and "1" (text), "0x01" (binary), "x1" (row marked for deletion).
  assert.equal(res.tally.matched, 6);
  assert.equal(res.tally.changed, 2);
  assert.deepEqual(res.tally.skipped, { type: 2, binary: 1, deleted: 1 });
});

test('scopes: one column, and selected blocks (each cell once, through the row filter)', async () => {
  const rows = [[1, 'x', 'x', null], [2, 'x', 'x', null], [3, 'x', 'x', null], [4, 'x', 'x', null]];
  const column = await runReplace(pass(rows, 'x', 'y', { areas: [{ from: 0, to: 3, cols: [2] }] }), { collect: true });
  assert.deepEqual(column.changes.map((c) => [c.r, c.c]), [[0, 2], [1, 2], [2, 2], [3, 2]]);
  // Two overlapping blocks in a grid showing only rows 1 and 3 (view rows 0 and 1).
  const view = [1, 3];
  const areas = [
    { from: 0, to: 1, cols: [1, 2], rowAt: (p) => view[p] },
    { from: 1, to: 1, cols: [2], rowAt: (p) => view[p] },
  ];
  assert.equal(areaSize(areas), 5);
  const sel = await runReplace(pass(rows, 'x', 'y', { areas }), { collect: true });
  assert.deepEqual(sel.changes.map((c) => [c.r, c.c]), [[1, 1], [1, 2], [3, 1], [3, 2]]);
});

test('a cell with a pending edit is replaced in the edited value', async () => {
  const rows = [[1, 'old', 'n', null]];
  const res = await runReplace(pass(rows, 'new', 'newer', { edits: { 0: { 1: 'new' } } }), { collect: true });
  assert.deepEqual(res.changes, [{ r: 0, c: 1, value: 'newer' }]);
});

test('cancelled: nothing comes back', async () => {
  const rows = Array.from({ length: 50_000 }, (_, i) => [i, 'a', 'a', null]);
  const res = await runReplace(pass(rows, 'a', 'b'), { collect: true, sliceMs: 0, cancelled: () => true });
  assert.equal(res, null);
});

// -- pending edits ---------------------------------------------------------------------------------

test('replacements become pending edits; the original value drops the edit; undo puts them back', () => {
  const rows = [[1, 'a', 'x', null], [2, 'b', 'y', null]];
  const keep = { 2: 'typed' };
  const edits = { 0: keep };
  const undo = applyChanges(edits, rows, [
    { r: 0, c: 1, value: 'A' },
    { r: 0, c: 2, value: 'x' }, // back to the original: no edit
    { r: 1, c: 1, value: 'B' },
  ]);
  assert.deepEqual(edits, { 0: { 1: 'A' }, 1: { 1: 'B' } });
  assert.equal(edits[0], keep, "the row's edit object is kept");
  // An edit typed after the replace stays.
  edits[1][1] = 'by hand';
  assert.equal(undoChanges(edits, undo), 2);
  assert.deepEqual(edits, { 0: { 2: 'typed' }, 1: { 1: 'by hand' } });
});

test('the find sees pending edits, so a replaced cell is no longer a match', () => {
  const rows = [['old'], ['old'], ['x']];
  const edits = { 0: { 0: 'new' } };
  const re = matcher({ text: 'old', caseSensitive: false });
  const h = emptyHits(1, rows.length);
  scan(rows, [0], re, 0, rows.length, h, edits);
  assert.deepEqual(Array.from(h.rows.slice(0, h.n)), [1]);
  assert.deepEqual(rowColumns(rows[0], [0], re, edits[0]), []);
  assert.deepEqual(Array.from(rowsWithColumn(rows, h, 0, re, edits)), [0]);
});

test('searchRows takes the edits too', async () => {
  const rows = [['a'], ['a']];
  const h = await searchRows(rows, 1, [0], matcher({ text: 'a', caseSensitive: false }), { cancelled: () => false, edits: { 1: { 0: 'b' } } });
  assert.equal(h.n, 1);
});

// -- a cut result read whole again --------------------------------------------------------------------

test('pending edits follow their rows when the whole result comes in another order', () => {
  const key = (row) => String(row[0]);
  const before = [[1, 'a'], [2, 'b'], [3, 'c']];
  const after = [[1, 'a'], [3, 'c'], [4, 'd'], [2, 'b']];
  const m = remapRows(before, after, [0, 1, 2], key);
  assert.deepEqual([...m.entries()].sort((x, y) => x[0] - y[0]), [[0, 0], [1, 3], [2, 1]]);
  // A row gone since (deleted on the server) is left out.
  const gone = remapRows(before, [[1, 'a'], [3, 'c']], [1], key);
  assert.equal(gone.size, 0);
});
