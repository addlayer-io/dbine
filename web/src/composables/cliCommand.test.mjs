// Tests for cliCommand.ts. Run: `node --test src/composables/cliCommand.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cliAction } from './cliCommand.ts';

const status = (over) => ({
  supported: true, link: '/usr/local/bin/dbine', app: '/Applications/DBine.app/Contents/MacOS/dbine',
  state: 'missing', blocked: null, ...over,
});

test('each link state offers its action', () => {
  assert.equal(cliAction(status({ state: 'missing' })), 'install');
  assert.equal(cliAction(status({ state: 'other_copy' })), 'update');
  assert.equal(cliAction(status({ state: 'current' })), 'remove');
});

test('another program, a blocked copy or another system offer nothing', () => {
  assert.equal(cliAction(status({ state: 'foreign' })), null);
  assert.equal(cliAction(status({ blocked: 'x' })), null);
  assert.equal(cliAction(status({ blocked: 'x', state: 'current' })), null);
  assert.equal(cliAction(status({ supported: false })), null);
});
