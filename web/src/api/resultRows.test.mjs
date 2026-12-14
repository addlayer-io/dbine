// Tests for putting a run's rows back together from its `rows` channel
// (resultRows.ts). Run: `node --test src/api/resultRows.test.mjs` from web/
// (Node 23.6+ strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { ResultRows } = await import('./resultRows.ts');

/** `n` rows of `cols` numbers, counting from `from`. */
const rowsOf = (n, cols = 1, from = 0) => Array.from({ length: n }, (_, r) => Array.from({ length: cols }, (_, c) => from + r * cols + c));
const meta = (n) => ({ columns: [], rows: [], total_rows: n, truncated: false, rows_affected: null });

test('batches keep their order and cover every row once', () => {
  const s = new ResultRows();
  const all = rowsOf(10_000, 3);
  for (let k = 0; k < all.length; k += 1_500) s.add({ result: 0, rows: all.slice(k, k + 1_500) });
  s.add({ result: 1, rows: [[7]] });
  const results = [meta(10_000), meta(1), meta(0)];
  s.fill(results);
  assert.deepEqual(results[0].rows, all);
  assert.deepEqual(results[1].rows, [[7]]);
  assert.deepEqual(results[2].rows, []);
});

test('a result its statement already showed keeps the same array', () => {
  const s = new ResultRows();
  // The statement ended (query-progress) before its rows arrived.
  const shown = s.rows(0);
  s.add({ result: 0, rows: rowsOf(3) });
  s.add({ result: 0, rows: rowsOf(2, 1, 3) });
  assert.equal(shown.length, 5);
  const results = [meta(5)];
  s.fill(results);
  assert.equal(results[0].rows, shown);
});

test('a batch goes through the live view of its rows', () => {
  const views = new Map();
  const pushed = [];
  const s = new ResultRows((i, raw) => views.get(i) ?? raw);
  const raw = s.rows(0);
  // A stand-in for the reactive proxy: same array, records the pushes.
  views.set(0, new Proxy(raw, { get: (t, k) => (k === 'push' ? (...a) => { pushed.push(a.length); return t.push(...a); } : t[k]) }));
  s.add({ result: 0, rows: rowsOf(4) });
  assert.deepEqual(pushed, [4]);
  assert.equal(raw.length, 4);
});

test('a reset replaces what the result had', () => {
  const s = new ResultRows();
  s.add({ result: 0, rows: rowsOf(3) });
  s.add({ result: 0, rows: rowsOf(2, 1, 100), reset: true });
  const results = [meta(2)];
  s.fill(results);
  assert.deepEqual(results[0].rows, [[100], [101]]);
});

test('the answer waits for batches that arrive after it', async () => {
  const s = new ResultRows();
  s.add({ result: 0, rows: rowsOf(2) });
  let done = false;
  const waiting = s.complete(3).then(() => { done = true; });
  await Promise.resolve();
  assert.equal(done, false);
  s.add({ result: 0, rows: rowsOf(1, 1, 2) });
  await Promise.resolve();
  assert.equal(done, false);
  s.add({ result: 1, rows: rowsOf(1) });
  await waiting;
  assert.equal(done, true);
  // Already there: resolves at once.
  await s.complete(3);
});

test('a big batch is pushed in slices', () => {
  const s = new ResultRows();
  const big = rowsOf(70_000);
  s.add({ result: 0, rows: big });
  const results = [meta(70_000)];
  s.fill(results);
  assert.equal(results[0].rows.length, 70_000);
  assert.deepEqual(results[0].rows[69_999], [69_999]);
});

test('results the channel never carried keep what the answer has', () => {
  const s = new ResultRows();
  const results = [{ ...meta(1), rows: [[1]] }];
  s.fill(results);
  assert.deepEqual(results[0].rows, [[1]]);
});
