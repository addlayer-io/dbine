// Settings › General › DuckDB extension repository: the field checks the
// value with the backend's rule (src-tauri/src/local_duckdb.rs) before it's
// saved, and an empty value goes back to DuckDB's own repository.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  DUCKDB_EXTENSION_REPOSITORY_SETTING, extensionRepositoryValue, validExtensionRepository,
} from './duckdbExtensionRepo.ts';

const read = (f) => readFileSync(new URL(f, import.meta.url), 'utf8');

test('http(s) addresses and full folder paths are accepted, empty too', () => {
  for (const ok of [
    '',
    '   ',
    'https://mirror.example.com/duckdb',
    'http://10.0.0.5:8080/ext',
    'HTTPS://Mirror.Example.com',
    '/srv/duckdb-extensions',
    'C:\\duckdb\\extensions',
    'd:/ext',
    '\\\\server\\share\\ext',
    "/srv/it's ext",
  ]) assert.equal(validExtensionRepository(ok), true, ok);
});

test('anything else is refused, as the backend does', () => {
  for (const bad of [
    'mirror.example.com',
    'https://',
    'https:///path',
    'https://host/a b',
    'ftp://host/ext',
    's3://bucket/ext',
    'relative/dir',
    './ext',
    'C:relative',
    '/srv/ext\nSET x = 1',
    '/srv/ext\u0000',
  ]) assert.equal(validExtensionRepository(bad), false, JSON.stringify(bad));
});

test('the value is kept trimmed, and empty clears the setting', () => {
  assert.equal(extensionRepositoryValue('  https://m.example.com  '), 'https://m.example.com');
  assert.equal(extensionRepositoryValue('   '), null);
  assert.equal(extensionRepositoryValue(''), null);
});

test('the key is the one the backend reads', () => {
  const rust = read('../../../src-tauri/src/local_duckdb.rs');
  assert.ok(
    rust.includes(`EXTENSION_REPOSITORY_SETTING: &str = "${DUCKDB_EXTENSION_REPOSITORY_SETTING}"`),
    'local_duckdb.rs reads another key',
  );
});

test('Settings › General shows the field', () => {
  const dialog = read('../components/SettingsDialog.vue');
  const general = dialog.split("section === 'general'\" class=\"st-body\"")[1].split('</section>')[0];
  assert.ok(general.includes('<DuckdbExtensionRepoSetting'), 'the field is not in Settings › General');
});
