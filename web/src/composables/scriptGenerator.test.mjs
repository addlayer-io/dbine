// Tests for the script generator's options. Run: `node --test
// src/composables/scriptGenerator.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { generateOptions } from './scriptGenerator.ts';

test('a folder takes no DROP and no data', () => {
  const o = { drop: true, if_exists: true, create: true, indexes: true, foreign_keys: true, definitions: true, data: true, data_limit: null };
  assert.deepEqual(generateOptions(o, 'folder', true, 5), { ...o, drop: false, data: false, data_limit: null });
  assert.deepEqual(generateOptions(o, 'file', true, 5), { ...o, data: true, data_limit: 5 });
  assert.deepEqual(generateOptions(o, 'editor', false, 5), { ...o, data: false, data_limit: null });
  assert.deepEqual(generateOptions(o, 'file', true, null), { ...o, data: true, data_limit: null });
});
