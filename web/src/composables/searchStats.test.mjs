// Vector search statistics and the comparison of two searches. Run:
// `node --test src/composables/searchStats.test.mjs` from web/. Not part of
// the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { compareSearches, queryVectorSummary, searchStats, summarize } from './searchStats.ts';

test('scores are summarized over the rows that have one', () => {
  const s = searchStats([0.9, 0.7, null, 0.5], 10, 12.5, null);
  assert.equal(s.requested, 10);
  assert.equal(s.returned, 4);
  assert.equal(s.timeMs, 12.5);
  assert.equal(s.score.min, 0.5);
  assert.equal(s.score.max, 0.9);
  assert.ok(Math.abs(s.score.avg - 0.7) < 1e-12);
  assert.equal(s.score.median, 0.7);
  assert.ok(Math.abs(s.gap12 - 0.2) < 1e-12);
  assert.equal(s.query, null);
});

test('the median of an even count is the mean of the middle two', () => {
  assert.equal(summarize([4, 1, 3, 2]).median, 2.5);
  assert.equal(summarize([]), null);
});

test('distances rank lowest first and the gap is still positive', () => {
  assert.ok(Math.abs(searchStats([0.1, 0.35], 2, null).gap12 - 0.25) < 1e-12);
});

test('no gap without two scores, no time when unknown', () => {
  const s = searchStats([0.9, null], 5, null);
  assert.equal(s.gap12, null);
  assert.equal(s.timeMs, null);
  assert.equal(searchStats([], 5, Number.NaN).score, null);
});

test('the query vector says its norm and whether it is normalized', () => {
  const q = queryVectorSummary([0.6, 0.8]);
  assert.equal(q.dims, 2);
  assert.ok(Math.abs(q.norm - 1) < 1e-12);
  assert.equal(q.normalized, true);
  assert.equal(queryVectorSummary([3, 4]).normalized, false);
  assert.equal(queryVectorSummary([]), null);
  assert.equal(queryVectorSummary([1, Number.NaN]), null);
});

test('two searches: overlap, ranks of the shared results and what only one found', () => {
  const d = compareSearches(
    { ids: ['a', 'b', 'c', 'd'], scores: [0.9, 0.8, 0.7, 0.6] },
    { ids: ['c', 'a', 'e'], scores: [0.95, 0.85, 0.5] },
  );
  assert.equal(d.overlap, 2);
  assert.equal(d.overlapPctA, 50);
  assert.ok(Math.abs(d.overlapPctB - 200 / 3) < 1e-9);
  assert.deepEqual(d.shared, [{ id: 'a', a: 1, b: 2 }, { id: 'c', a: 3, b: 1 }]);
  assert.deepEqual(d.onlyA, ['b', 'd']);
  assert.deepEqual(d.onlyB, ['e']);
  assert.equal(d.scoreA.max, 0.9);
  assert.equal(d.scoreB.min, 0.5);
});

test('a repeated id keeps its first rank and empty sides give 0%', () => {
  const d = compareSearches({ ids: ['x', 'x', 'y'], scores: [] }, { ids: ['x'], scores: [] });
  assert.deepEqual(d.shared, [{ id: 'x', a: 1, b: 1 }]);
  assert.equal(d.overlapPctA, 50);
  const e = compareSearches({ ids: [], scores: [] }, { ids: [], scores: [] });
  assert.equal(e.overlapPctA, 0);
  assert.equal(e.scoreA, null);
});
