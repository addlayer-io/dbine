// What each MCP client's install bar offers (Settings › MCP).
// Run: `node --test src/composables/mcpSetup.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { canRemove, setupAction } from './mcpSetup.ts';

test('install where DBine is missing, update where it is outdated', () => {
  assert.equal(setupAction({ state: 'not_detected' }), 'install');
  assert.equal(setupAction({ state: 'not_installed' }), 'install');
  assert.equal(setupAction({ state: 'outdated' }), 'update');
});

test('nothing to install when current, or when the file cannot be read', () => {
  assert.equal(setupAction({ state: 'installed' }), null);
  assert.equal(setupAction({ state: 'malformed' }), null);
  assert.equal(setupAction(undefined), null);
});

test('remove only where there is an entry', () => {
  assert.equal(canRemove({ state: 'installed' }), true);
  assert.equal(canRemove({ state: 'outdated' }), true);
  for (const state of ['not_detected', 'not_installed', 'malformed']) assert.equal(canRemove({ state }), false);
  assert.equal(canRemove(undefined), false);
});
