// Tests for what the Docker offer lists and remembers. Run: `node --test
// src/composables/dockerDetect.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { afterAnswer, anotherDialogOpen, dismissKey, offered, pickState } from './dockerDetect.ts';

const item = (name, driver, port, extra = {}) => ({
  key: name, name, driver, port, source_kind: `${driver}:latest`, unsupported: null, existing: null, ...extra,
});

test('a container is remembered by its name, engine and port', () => {
  assert.equal(dismissKey(item('shop-db', 'postgres', 5432)), 'shop-db|postgres|5432');
});

test('saved, unsupported and dismissed containers are not offered', () => {
  const items = [
    item('shop-db', 'postgres', 5432),
    item('saved', 'mysql', 3306, { existing: 'MySQL local' }),
    item('odd', '', 1234, { unsupported: 'no driver' }),
    item('old', 'redis', 6379),
  ];
  assert.deepEqual(offered(items, ['old|redis|6379']).map((i) => i.name), ['shop-db']);
});

test('a new container, or the same name on another port or engine, is asked again', () => {
  const dismissed = ['shop-db|postgres|5432'];
  assert.deepEqual(offered([item('shop-db', 'postgres', 5433)], dismissed).length, 1);
  assert.deepEqual(offered([item('shop-db', 'mysql', 5432)], dismissed).length, 1);
  assert.deepEqual(offered([item('new-db', 'postgres', 5432)], dismissed).length, 1);
  assert.deepEqual(offered([item('shop-db', 'postgres', 5432)], dismissed).length, 0);
});

test("\"don't ask again\" remembers what was shown and not imported", () => {
  const shown = [item('a', 'postgres', 1), item('b', 'mysql', 2), item('c', 'redis', 3)];
  assert.deepEqual(afterAnswer(['x|y|1'], shown, ['a'], true).sort(), ['b|mysql|2', 'c|redis|3', 'x|y|1']);
  // Without it, nothing new is remembered: next start asks again.
  assert.deepEqual(afterAnswer(['x|y|1'], shown, [], false), ['x|y|1']);
  // Not twice.
  assert.deepEqual(afterAnswer(['b|mysql|2'], shown, ['a', 'c'], true), ['b|mysql|2']);
});

test('the select-all checkbox follows the rows', () => {
  const items = [item('a', 'postgres', 1), item('b', 'mysql', 2)];
  assert.equal(pickState(new Set(), items), 'none');
  assert.equal(pickState(new Set(['a']), items), 'some');
  assert.equal(pickState(new Set(['a', 'b']), items), 'all');
  assert.equal(pickState(new Set(['a', 'gone']), items.slice(0, 1)), 'all');
});

test('the offer waits while another dialog is open', () => {
  const doc = (...displays) => ({ querySelectorAll: () => displays.map((d) => ({ style: { display: d }, hidden: false })) });
  assert.equal(anotherDialogOpen(doc()), false);
  assert.equal(anotherDialogOpen(doc('none', 'none')), false);
  assert.equal(anotherDialogOpen(doc('none', '')), true);
});
