// Tests for the exact row keys a driver gives (rowKeys.ts, MongoDB's
// compound `_id`): taken once per result, as it arrives, and bound to each
// row itself, so they follow it through a local sort and an applied delete,
// and an outcome handed back later never re-binds them by place. Run:
// `node --test src/composables/rowKeys.test.mjs` from web/. Not part of the
// app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { takeRowKeys, rowKeyOf } = await import('./rowKeys.ts');

const ids = ['x', 'y', 'z'];
function result() {
  return {
    columns: [{ name: '_id', type_name: '' }, { name: 'n', type_name: '' }],
    rows: ids.map((id, i) => [`{"k":"${id}"}`, i]),
    total_rows: 3, truncated: false, rows_affected: null,
    row_keys: ids.map((id) => ({ _id: { k: id } })),
  };
}
const keyOf = (row) => rowKeyOf(row)?._id?.k;

test('each row keeps its own key through a sort, an applied delete and a handed-back outcome', () => {
  const r = result();
  takeRowKeys(r);
  assert.deepEqual(r.rows.map(keyOf), ['x', 'y', 'z']);
  // Never read by place again: the result no longer carries them.
  assert.equal(r.row_keys, undefined);
  // A local sort replaces the rows in a new order.
  r.rows = [r.rows[2], r.rows[0], r.rows[1]];
  // An applied delete takes a row out in place.
  r.rows.splice(1, 1);
  // A run cancelled at its confirmation hands this outcome back to the pane.
  takeRowKeys(r);
  assert.deepEqual(r.rows.map(keyOf), ['z', 'y']);
  // A row the grid added has none: its key is its cells.
  r.rows.push(['{"k":"w"}', 9]);
  takeRowKeys(r);
  assert.equal(keyOf(r.rows[2]), undefined);
});

test('a copy of a result made before it was taken binds no row by place', () => {
  const r = result();
  const copy = { ...r, rows: r.rows };
  takeRowKeys(r);
  r.rows.splice(0, 1);
  takeRowKeys(copy);
  assert.deepEqual(r.rows.map(keyOf), ['y', 'z']);
});

test('a key entry of null, or a result without keys, binds nothing', () => {
  const r = result();
  r.row_keys = [null, { _id: { k: 'y' } }, null];
  takeRowKeys(r);
  assert.deepEqual(r.rows.map(keyOf), [undefined, 'y', undefined]);
  const none = result();
  delete none.row_keys;
  takeRowKeys(none);
  assert.equal(keyOf(none.rows[0]), undefined);
});
