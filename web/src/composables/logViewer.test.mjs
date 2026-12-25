// Tests for Configuración › Logs (logViewer.ts): filters, pages joined
// across their boundaries, the follow cap and copying. Run:
// `node --test src/composables/logViewer.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { capEntries, copyText, driverSources, filterEntries, matchesFilter, mergeNewer, mergeOlder, rangeOffsets, shownMessage } = await import('./logViewer.ts');

let next = 0;
function entry(level, message, extra = {}) {
  const offset = extra.offset ?? (next += 100);
  const raw = level ? `2026-12-24T10:00:00Z ${level.toUpperCase()} dbine_lib::x: ${message}` : message;
  return { offset, ts: level ? '2026-12-24T10:00:00Z' : null, level, target: level ? 'dbine_lib::x' : null, source: 'app', message, raw, ...extra };
}

const all = { level: 'trace', text: '', source: '' };

test('the level filter shows that level and the more severe ones', () => {
  const es = ['error', 'warn', 'info', 'debug', 'trace'].map((l) => entry(l, l));
  const at = (level) => filterEntries(es, { ...all, level }).map((e) => e.level);
  assert.deepEqual(at('error'), ['error']);
  assert.deepEqual(at('warn'), ['error', 'warn']);
  assert.deepEqual(at('info'), ['error', 'warn', 'info']);
  assert.deepEqual(at('trace'), ['error', 'warn', 'info', 'debug', 'trace']);
  // A headless piece is never hidden by the level.
  assert.ok(matchesFilter(entry(null, '   at frame'), { ...all, level: 'error' }));
});

test('the text filter is case-insensitive and reads every line of the entry', () => {
  const trace = entry('error', 'panicked', { raw: '2026 ERROR panic: panicked\n   0: Oracle::Fetch failed' });
  const other = entry('info', 'connected');
  assert.deepEqual(filterEntries([trace, other], { ...all, text: 'oracle::fetch' }), [trace]);
  assert.deepEqual(filterEntries([trace, other], { ...all, text: '  CONNECTED ' }), [other]);
  assert.deepEqual(filterEntries([trace, other], { ...all, text: '   ' }), [trace, other]);
  assert.deepEqual(filterEntries([trace, other], { ...all, text: 'nothing like it' }), []);
});

test('the source filter: the app, the UI, any driver or one driver', () => {
  const app = entry('info', 'a');
  const ui = entry('error', 'b', { source: 'ui' });
  const ora = entry('info', 'c', { source: 'driver:dbine-driver-oracle' });
  const db2 = entry('warn', 'd', { source: 'driver:dbine-driver-odbc' });
  const es = [app, ui, ora, db2];
  assert.deepEqual(filterEntries(es, { ...all, source: 'all' }), es);
  assert.deepEqual(filterEntries(es, { ...all, source: 'app' }), [app]);
  assert.deepEqual(filterEntries(es, { ...all, source: 'ui' }), [ui]);
  assert.deepEqual(filterEntries(es, { ...all, source: 'driver' }), [ora, db2]);
  assert.deepEqual(filterEntries(es, { ...all, source: 'driver:dbine-driver-oracle' }), [ora]);
  assert.deepEqual(driverSources(es), ['driver:dbine-driver-odbc', 'driver:dbine-driver-oracle']);
  // Filters combine.
  assert.deepEqual(filterEntries(es, { level: 'warn', text: 'D', source: 'driver' }), [db2]);
});

test('an older page takes back the lines held at the top that continue its last entry', () => {
  const older = [entry('info', 'one', { offset: 0 }), entry('error', 'boom', { offset: 50 })];
  const held = [entry(null, '   at frame 2', { offset: 120 }), entry('info', 'after', { offset: 140 })];
  const merged = mergeOlder(older, held);
  assert.equal(merged.length, 3);
  assert.equal(merged[1].offset, 50);
  assert.match(merged[1].raw, /boom\n {3}at frame 2$/);
  assert.equal(merged[2].message, 'after');
  // Nothing to join: just before.
  assert.deepEqual(mergeOlder(older, [held[1]]).map((e) => e.offset), [0, 50, 140]);
  assert.deepEqual(mergeOlder([], held), held);
});

test('follow mode appends, and a headless first entry continues the newest one held', () => {
  const held = [entry('info', 'one', { offset: 0 }), entry('error', 'boom', { offset: 50 })];
  const merged = mergeNewer(held, [entry(null, '  caused by: io', { offset: 90 }), entry('warn', 'w', { offset: 110 })]);
  assert.deepEqual(merged.map((e) => e.offset), [0, 50, 110]);
  assert.match(merged[1].raw, /boom\n {2}caused by: io$/);
  assert.deepEqual(mergeNewer(held, []), held);
  // The originals stay as they were.
  assert.doesNotMatch(held[1].raw, /caused/);
});

test('the cap keeps the newest entries and moves the start to the first kept', () => {
  const es = [0, 10, 20, 30, 40].map((offset) => entry('info', `m${offset}`, { offset }));
  assert.deepEqual(capEntries(es, 0, 10), { entries: es, start: 0 });
  const capped = capEntries(es, 0, 2);
  assert.deepEqual(capped.entries.map((e) => e.offset), [30, 40]);
  assert.equal(capped.start, 30);
});

test('copy gives the selected entries whole, oldest first, as in the file', () => {
  const es = [
    entry('info', 'a', { offset: 0, raw: 'line a' }),
    entry('error', 'b', { offset: 10, raw: 'line b\n  trace b' }),
    entry('info', 'c', { offset: 30, raw: 'line c' }),
  ];
  assert.equal(copyText(es, new Set([30, 10])), 'line b\n  trace b\nline c');
  assert.equal(copyText(es, new Set()), '');
});

test('a shift-click range follows the order on screen', () => {
  const shown = [40, 30, 20, 10].map((offset) => entry('info', 'x', { offset }));
  assert.deepEqual(rangeOffsets(shown, 30, 10), [30, 20, 10]);
  assert.deepEqual(rangeOffsets(shown, 10, 40), [40, 30, 20, 10]);
  assert.deepEqual(rangeOffsets(shown, 99, 20), [20]);
});

test("a driver host's line drops the package prefix the source column already shows", () => {
  const e = entry('info', '[dbine-driver-oracle] client loaded', { source: 'driver:dbine-driver-oracle' });
  assert.equal(shownMessage(e), 'client loaded');
  assert.equal(shownMessage(entry('info', '[x] kept')), '[x] kept');
});
