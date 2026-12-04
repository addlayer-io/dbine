// Tests for the table designer's draft mode (the ER diagram's panel). Run:
// `node --test src/composables/designerDraft.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { FK_ACTIONS, checksUsing, origOf } from './designerDraft.ts';

test('a designer row is "existing" only when the database has it', () => {
  assert.equal(origOf('id', false, null), null);
  assert.equal(origOf('id', true, null), 'id');
  assert.equal(origOf('id', true, new Set(['id'])), 'id');
  assert.equal(origOf('nuevo', true, new Set(['id'])), null);
  assert.deepEqual([...FK_ACTIONS], ['CASCADE', 'SET NULL', 'SET DEFAULT', 'RESTRICT', 'NO ACTION']);
});

test('a CHECK names a column only as a whole word, quoted or not', () => {
  const checks = [{ name: 'a', expression: 'price > 0' }, { name: 'b', expression: '"Price" < 10' }, { name: 'c', expression: '`price` <> 1 AND [price] IS NOT NULL' },
    { name: 'd', expression: 'price_min >= 0' }, { name: 'e', expression: "note <> 'price'" }];
  assert.deepEqual(checksUsing(checks, ['price']).map((c) => c.name), ['a', 'b', 'c']);
  assert.deepEqual(checksUsing(checks, []), []);
});
