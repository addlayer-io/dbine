// Tests for rowCount.ts. Run: `node --test src/composables/rowCount.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { badge, countable, totalUnknown } from './rowCount.ts';

const t = (key, opts = {}) => `${key}{${Object.entries(opts).map(([k, v]) => `${k}=${v}`).join(',')}}`;
const fmt = (n) => n.toLocaleString('es-AR');
const rows = (n) => Array.from({ length: n }, (_, i) => [i]);

test('an exact total never gets a +, truncated or not (the old badge did)', () => {
  const r = { total_rows: 2_000_000, truncated: true, rows: rows(5_000) };
  assert.equal(totalUnknown(r), false);
  assert.deepEqual(badge(r, null, true, fmt, t), { text: '2.000.000', action: null, tip: null });
  assert.equal(badge({ ...r, total_exact: true }, null, true, fmt, t).text, '2.000.000');
  assert.equal(badge({ total_rows: 12, truncated: false, rows: rows(12) }, null, true, fmt, t).text, '12');
});

test('a read stopped at the cap: "5.000+", a button that counts', () => {
  const r = { total_rows: 5_000, truncated: true, rows: rows(5_000), total_exact: false };
  assert.ok(totalUnknown(r) && countable(r));
  assert.deepEqual(badge(r, null, true, fmt, t), { text: '5.000+', action: 'count', tip: 'results:count.tip{}' });
  // Where nothing can count (a notebook's pane): the '+' without the button.
  assert.deepEqual(badge(r, null, false, fmt, t), { text: '5.000+', action: null, tip: null });
});

test('counting, then "5.000 de N"; a failed or cancelled count goes back to 5.000+', () => {
  const r = { total_rows: 5_000, truncated: true, rows: rows(5_000), total_exact: false };
  assert.deepEqual(badge(r, { counting: true }, true, fmt, t), { text: 'results:count.counting{}', action: 'cancel', tip: 'results:count.cancel{}' });
  const counted = { ...r, total_rows: 2_000_000, total_exact: true };
  assert.equal(badge(counted, { counted: 2_000_000 }, true, fmt, t).text, 'results:count.of{shown=5.000,total=2.000.000}');
  assert.equal(badge(r, null, true, fmt, t).text, '5.000+');
});

test('a driver that stops by itself keeps its + (no count offered)', () => {
  const r = { total_rows: 5_000, truncated: true, rows: rows(5_000) };
  assert.ok(totalUnknown(r));
  assert.equal(countable(r), false);
  assert.deepEqual(badge(r, null, true, fmt, t), { text: '5.000+', action: null, tip: null });
});
