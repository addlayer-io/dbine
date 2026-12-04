// Tests for find in files' preview and editor spot helpers. Run:
// `node --test src/composables/findPreview.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build: nothing
// imports this file.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { previewParts, spotRange } from './findPreview.ts';

test('a preview splits around its match, in UTF-16 units as the backend counts', () => {
  assert.deepEqual(previewParts({ preview: '-- ñandú 🦤 total', preview_at: 12, length: 5 }), ['-- ñandú 🦤 ', 'total', '']);
  assert.deepEqual(previewParts({ preview: 'abc', preview_at: 1, length: 10 }), ['a', 'bc', '']);
});

test('a spot is clamped to its line', () => {
  assert.deepEqual(spotRange(100, 10, 3, 4), { anchor: 102, head: 106 });
  assert.deepEqual(spotRange(100, 10, 9, 4), { anchor: 108, head: 110 });
  assert.deepEqual(spotRange(100, 10, 50, 4), { anchor: 110, head: 110 });
});
