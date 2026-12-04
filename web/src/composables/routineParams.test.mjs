// Tests for the routine signature cache (routineParams.ts): one read per
// routine for the connection as it is now, a failure asked again after
// RETRY_MS, an answer kept even when empty. Run:
// `node --test src/composables/routineParams.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
const stubs = {
  '../api/functions': 'export const functionsApi = { routineParameters: (c, d, r) => globalThis.fake.read(c, d, r) };',
  '../stores/connections': 'export const useConnectionsStore = () => globalThis.fake.store;',
};
export async function resolve(spec, ctx, next) {
  if (stubs[spec]) return { url: 'data:text/javascript,' + encodeURIComponent(stubs[spec]), shortCircuit: true };
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));

const asked = [];
const store = { live: {}, isConnected(id) { return this.live[id]?.status === 'connected'; } };
globalThis.fake = {
  store,
  read(connectionId, database, routine) {
    let answer, fail;
    const p = new Promise((res, rej) => { answer = res; fail = rej; });
    asked.push({ connectionId, database, routine, answer, fail });
    return p;
  },
};
const { RETRY_MS } = await import('./functionCatalog.ts');
const { AskAgain, loadRoutineSignatures, routineKey, routineSignatures, shouldAskRoutine, wantsRoutine } = await import('./routineParams.ts');
const tick = () => new Promise((r) => setTimeout(r, 0));

test('a failed routine read waits RETRY_MS; an answer is kept, even empty', () => {
  assert.equal(shouldAskRoutine(undefined, 1000), true);
  assert.equal(shouldAskRoutine({ list: null, loading: true, failedAt: 0 }, 10 ** 9), false);
  assert.equal(shouldAskRoutine({ list: null, loading: false, failedAt: 1000 }, 1000 + RETRY_MS - 1), false);
  assert.equal(shouldAskRoutine({ list: null, loading: false, failedAt: 1000 }, 1000 + RETRY_MS), true);
  assert.equal(shouldAskRoutine({ list: [], loading: false, failedAt: 0 }, 10 ** 9), false);
  assert.equal(wantsRoutine({ name: 'upper', kind: 'scalar', schema: '' }), false);
  assert.equal(wantsRoutine({ name: 'total', kind: 'scalar', schema: 'sales' }), true);
  assert.equal(wantsRoutine({ name: 'p', kind: 'procedure', schema: '' }), true);
});

test('routines are told apart by case and by kind', () => {
  // PostgreSQL's "Total" and total are two functions; the key is the
  // catalog entry's own spelling.
  assert.notEqual(routineKey('public', 'Total', 'scalar'), routineKey('public', 'total', 'scalar'));
  assert.notEqual(routineKey('Sales', 'f', 'scalar'), routineKey('sales', 'f', 'scalar'));
  // MySQL's function f and procedure f.
  assert.notEqual(routineKey('', 'f', 'procedure'), routineKey('', 'f', 'scalar'));
  // Every other kind is a function.
  assert.equal(routineKey('s', 'f', 'scalar'), routineKey('s', 'f', 'table'));
});

test('something asked for is asked again only after RETRY_MS', () => {
  const ask = new AskAgain();
  assert.equal(ask.now('schema', 1000), true);
  assert.equal(ask.now('schema', 1000 + RETRY_MS - 1), false);
  assert.equal(ask.now('routine', 1001), true);
  assert.equal(ask.now('schema', 1000 + RETRY_MS), true);
  ask.clear();
  assert.equal(ask.now('routine', 1002), true);
});

test('one read per routine while the connection stays as it is; its answer joins the record', async () => {
  asked.length = 0;
  store.live.c1 = { status: 'connected' };
  loadRoutineSignatures('c1', 'db', 'sales', 'total', 'scalar');
  loadRoutineSignatures('c1', 'db', 'sales', 'total', 'aggregate');
  assert.equal(asked.length, 1);
  assert.deepEqual(asked[0].routine, { kind: 'function', schema: 'sales', name: 'total' });
  const before = routineSignatures('c1', 'db');
  const sig = [{ params: [{ name: 'a', data_type: 'int', mode: 'in', has_default: false }], returns: 'int' }];
  asked[0].answer(sig);
  await tick();
  assert.deepEqual(routineSignatures('c1', 'db')[routineKey('sales', 'total', 'scalar')], sig);
  assert.notEqual(routineSignatures('c1', 'db'), before);
  loadRoutineSignatures('c1', 'db', 'sales', 'total', 'scalar');
  assert.equal(asked.length, 1);
  // A procedure with no schema is named without one; an empty answer is kept.
  loadRoutineSignatures('c1', 'db', '', 'cerrar', 'procedure');
  assert.deepEqual(asked[1].routine, { kind: 'procedure', schema: null, name: 'cerrar' });
  asked[1].answer([]);
  await tick();
  assert.deepEqual(routineSignatures('c1', 'db')[routineKey('', 'cerrar', 'procedure')], []);
  loadRoutineSignatures('c1', 'db', '', 'cerrar', 'procedure');
  assert.equal(asked.length, 2);
  // A function of the same name is another routine.
  loadRoutineSignatures('c1', 'db', '', 'cerrar', 'scalar');
  assert.equal(asked.length, 3);
  assert.deepEqual(asked[2].routine, { kind: 'function', schema: null, name: 'cerrar' });
});

test('a failure is asked again only later; a reconnect reads again; a closed connection reads nothing', async () => {
  asked.length = 0;
  store.live.c2 = { status: 'connected' };
  loadRoutineSignatures('c2', '', 's', 'f', 'scalar');
  asked[0].fail(new Error('x'));
  await tick();
  assert.equal(routineSignatures('c2', '')[routineKey('s', 'f', 'scalar')], undefined);
  loadRoutineSignatures('c2', '', 's', 'f', 'scalar');
  assert.equal(asked.length, 1);
  store.live.c2 = { status: 'connected' };
  assert.deepEqual(routineSignatures('c2', ''), {});
  loadRoutineSignatures('c2', '', 's', 'f', 'scalar');
  assert.equal(asked.length, 2);
  store.live.c3 = { status: 'disconnected' };
  loadRoutineSignatures('c3', '', 's', 'f', 'scalar');
  assert.equal(asked.length, 2);
});
