// Tests for the file field's picker. Run: `node --test
// src/composables/filePicker.test.mjs` from web/ (Node 23.6+ strips the
// TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pickerOptions } from './filePicker.ts';

const field = (extra = {}) => ({ key: 'host', label: 'host', kind: { type: 'file' }, required: true, secret: false, placeholder: '', default: '', help: '', ...extra });

test('a field marked directory picks a folder', () => {
  assert.deepEqual(pickerOptions(field({ directory: true })), { multiple: false, directory: true });
});

test('a plain file field, or one from an older driver without the flag, picks a file', () => {
  assert.deepEqual(pickerOptions(field()), { multiple: false, directory: false });
  assert.deepEqual(pickerOptions(field({ directory: false })), { multiple: false, directory: false });
});
