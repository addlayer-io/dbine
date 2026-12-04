// Tests for the table designer's draft mode (the ER diagram's panel). Run:
// `node --test src/composables/designerDraft.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { FK_ACTIONS, origOf } from './designerDraft.ts';

test('a designer row is "existing" only when the database has it', () => {
  assert.equal(origOf('id', false, null), null);
  assert.equal(origOf('id', true, null), 'id');
  assert.equal(origOf('id', true, new Set(['id'])), 'id');
  assert.equal(origOf('nuevo', true, new Set(['id'])), null);
  assert.deepEqual([...FK_ACTIONS], ['CASCADE', 'SET NULL', 'SET DEFAULT', 'RESTRICT', 'NO ACTION']);
});
