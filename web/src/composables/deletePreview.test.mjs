// Tests for the delete preview's rows, texts and child filters
// (docs/delete-preview.md). Run: `node --test src/composables/deletePreview.test.mjs`
// from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { actionLabel, childFilters, impactRows, impactText, impactTotals, showsImpact, tableLabel } from './deletePreview.ts';

const node = (name, action, rows, children = [], extra = {}) => ({
  table: { kind: 'table', schema: 'public', name },
  constraint: `fk_${name}`,
  columns: ['order_id'],
  ref_columns: ['id'],
  action,
  rows,
  error: null,
  repeated: false,
  truncated: false,
  children,
  ...extra,
});

const preview = (items, blocking = 0, extra = {}) => ({ supported: true, enforced: true, items, blocking, partial: null, ...extra });

test('the tree reads depth first, each table right before what it takes with it', () => {
  const tree = [
    node('order_items', 'cascade', 9, [node('item_notes', 'cascade', 4), node('item_locks', 'block', 1)]),
    node('shipments', 'set_null', 3),
  ];
  const rows = impactRows(tree);
  assert.deepEqual(rows.map((r) => [r.node.table.name, r.depth, r.id]), [
    ['order_items', 0, '0'],
    ['item_notes', 1, '0.0'],
    ['item_locks', 1, '0.1'],
    ['shipments', 0, '1'],
  ]);
  assert.deepEqual(impactTotals(preview(tree, 1)), { deleted: 13, changed: 3, blocking: 1 });
});

test('each action has its own text, with the count and the key columns', () => {
  assert.deepEqual(impactText(node('t', 'cascade', 9)), { key: 'applyEdits:impact.cascade', values: { count: 9 } });
  assert.deepEqual(impactText(node('t', 'set_null', 3)), { key: 'applyEdits:impact.setNull', values: { count: 3, columns: 'order_id' } });
  assert.deepEqual(impactText(node('t', 'set_default', 2, [], { columns: ['a', 'b'] })), { key: 'applyEdits:impact.setDefault', values: { count: 2, columns: 'a, b' } });
  assert.deepEqual(impactText(node('t', 'block', 2)), { key: 'applyEdits:impact.block', values: { count: 2 } });
  assert.deepEqual(impactText(node('t', 'block', 0)), { key: 'applyEdits:impact.blockNone', values: { count: 0 } });
  assert.deepEqual(impactText(node('t', 'block', null, [], { error: 'permission denied' })), { key: 'applyEdits:impact.failed', values: { error: 'permission denied' } });
  assert.deepEqual(impactText(node('t', 'cascade', null)), { key: 'applyEdits:impact.notCounted', values: {} });
  assert.equal(actionLabel('set_default'), 'SET DEFAULT');
  assert.equal(actionLabel('block'), 'NO ACTION');
  assert.equal(tableLabel({ kind: 'table', schema: null, name: 'x' }), 'x');
});

test('the dialog shows a preview only where the engine enforces keys and there is something to say', () => {
  assert.equal(showsImpact(null), false);
  assert.equal(showsImpact({ ...preview([]), supported: false }), false);
  assert.equal(showsImpact(preview([])), false);
  assert.equal(showsImpact(preview([node('t', 'block', 0)])), true);
  // SQLite with `PRAGMA foreign_keys = OFF`: it says nothing cascades.
  assert.equal(showsImpact({ ...preview([]), enforced: false }), true);
});

const link = (name, cols, otherColumns, schema = 'public') => ({ table: { kind: 'table', schema, name }, cols, otherColumns, name: null });

test('a first-level key opens its rows filtered by the deleted rows\' values', () => {
  const rows = [[1, 'a'], [2, 'b'], [2, 'c'], [null, 'd']];
  const children = [link('shipments', [0], ['order_id']), link('other', [0], ['order_id'])];
  assert.deepEqual(childFilters(node('shipments', 'set_null', 3), children, rows), [{ column: 'order_id', op: 'in', values: [1, 2] }]);
  assert.deepEqual(childFilters(node('shipments', 'set_null', 3), children, rows.slice(0, 1)), [{ column: 'order_id', op: 'eq', values: [1] }]);
  // Names match ignoring case (Oracle's uppercase catalog).
  const upper = { ...node('SHIPMENTS', 'cascade', 1), columns: ['ORDER_ID'] };
  assert.deepEqual(childFilters(upper, children, rows.slice(0, 1)), [{ column: 'order_id', op: 'eq', values: [1] }]);
  // Nothing to open: no rows, no link, a key the result doesn't hold.
  assert.equal(childFilters(node('shipments', 'set_null', 0), children, rows), null);
  assert.equal(childFilters(node('missing', 'cascade', 2), children, rows), null);
  assert.equal(childFilters(node('shipments', 'cascade', 2), children, []), null);
});

test('a key of several columns opens only for one deleted row', () => {
  const two = { ...node('lines', 'cascade', 4), columns: ['oa', 'ob'] };
  const children = [link('lines', [0, 1], ['oa', 'ob'])];
  assert.deepEqual(childFilters(two, children, [[7, 'x']]), [
    { column: 'oa', op: 'eq', values: [7] },
    { column: 'ob', op: 'eq', values: ['x'] },
  ]);
  assert.equal(childFilters(two, children, [[7, 'x'], [8, 'y']]), null);
  assert.equal(childFilters(two, children, [[7, null]]), null);
});
