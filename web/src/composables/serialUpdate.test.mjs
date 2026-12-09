import { test } from 'node:test';
import assert from 'node:assert/strict';

const { serialUpdate } = await import('./serialUpdate.ts');

// A store whose reads and writes take a while, like the sealed store.
function slowStore(initial) {
  let value = initial;
  const wait = () => new Promise((r) => setTimeout(r, 5));
  return {
    load: async () => { await wait(); return [...value]; },
    save: async (v) => { await wait(); value = v; return true; },
    get: () => value,
  };
}

test('two tabs saving at once keep both snapshots', async () => {
  const s = slowStore(['old']);
  const update = serialUpdate(s.load, s.save);
  await Promise.all([update((l) => ['a', ...l]), update((l) => ['b', ...l])]);
  assert.deepEqual(s.get(), ['b', 'a', 'old']);
});

test('a delete in one tab keeps what another tab just saved', async () => {
  const s = slowStore(['x', 'y']);
  const update = serialUpdate(s.load, s.save);
  await Promise.all([update((l) => ['new', ...l]), update((l) => l.filter((n) => n !== 'x'))]);
  assert.deepEqual(s.get(), ['new', 'y']);
});

test('no store: nothing is written', async () => {
  let saved = false;
  const update = serialUpdate(async () => null, async () => { saved = true; return true; });
  assert.equal(await update((l) => l), null);
  assert.equal(saved, false);
});

test('a failed change does not block the next one', async () => {
  const s = slowStore([]);
  const update = serialUpdate(s.load, s.save);
  await assert.rejects(update(() => { throw new Error('boom'); }));
  assert.deepEqual(await update((l) => ['ok', ...l]), ['ok']);
});
