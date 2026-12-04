// Tests for a schema sync that may ask first on production (the ER diagram's
// run). Run: `node --test src/composables/syncRun.test.mjs` from web/. Not
// part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { runConfirmed } from './syncRun.ts';

test('a production run asks with what the backend listed, then runs confirmed', async () => {
  const items = [{ index: 0, keyword: 'DROP', destructive: true }];
  const calls = [];
  const run = (answers) => async (confirm) => { calls.push(confirm); return answers.shift(); };
  const never = async () => assert.fail('no question');
  assert.deepEqual(await runConfirmed(run([{ done: 1, failed: null }]), never, false), { done: 1, failed: null });
  assert.deepEqual(calls.splice(0), [false]);
  let asked = null;
  const r = await runConfirmed(run([{ done: 0, failed: null, needs_confirmation: items }, { done: 1, failed: null }]), async (i) => { asked = i; return true; }, false);
  assert.deepEqual([calls.splice(0), asked, r], [[false, true], items, { done: 1, failed: null }]);
  assert.equal(await runConfirmed(run([{ done: 0, failed: null, needs_confirmation: items }]), async () => false, false), null);
  assert.deepEqual(calls.splice(0), [false], 'declined: nothing more runs');
  await runConfirmed(run([{ done: 1, failed: null }]), never, true);
  assert.deepEqual(calls.splice(0), [true], 'a quieted tab is confirmed from the start');
});
