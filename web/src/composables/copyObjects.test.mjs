// Tests for a copy's object list (copyObjects.ts): read from the server at
// the moment of the copy, never what the explorer happens to hold.
// Run: `node --test src/composables/copyObjects.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { copyObjects } = await import('./copyObjects.ts');

const table = (name) => ({ kind: 'table', schema: null, name });

/** The connections store as far as a copy sees it: `held` is the list the
 *  explorer loaded before, `server` what the database has now. Like the
 *  store's `loadAllObjects`, only `force` reads the server again. */
function store(held, server, failure = null) {
  const objects = { key: { status: 'ready', items: held, error: null } };
  return {
    objects,
    async loadAllObjects(_connectionId, _database, force = false) {
      if (!force && objects.key.status === 'ready') return;
      objects.key = failure
        ? { status: 'error', items: [], error: failure }
        : { status: 'ready', items: server, error: null };
    },
  };
}

test('a table created outside DBine after the explorer loaded is in the copy', async () => {
  const conns = store([table('orders')], [table('orders'), table('customers')]);
  assert.deepEqual(await copyObjects(conns, 'c', 'db', 'key'), [table('orders'), table('customers')]);
});

test('a list that cannot be read fails the copy instead of calling the database empty', async () => {
  const conns = store([table('orders')], [], 'connection lost');
  await assert.rejects(copyObjects(conns, 'c', 'db', 'key'), /connection lost/);
});
