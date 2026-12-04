// Tests for the pivot table's settings by column name (pivotSettings.ts).
// Run: `node --test src/composables/pivotSettings.test.mjs` from web/ (Node
// 23.6+ strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { defaultPivot, readPivotSettings, resolvePivot, writePivotSettings } from './pivotSettings.ts';

const COUNT = { column: null, func: 'count' };

test('defaults: the first text column as rows, counting rows', () => {
  assert.deepEqual(defaultPivot(['id', 'region', 'v'], [0, 2]), { rows: ['region'], columns: [], values: [COUNT], scale: false });
  assert.deepEqual(defaultPivot(['n', 'v'], [0, 1]), { rows: [], columns: [], values: [COUNT], scale: false });
});

test('resolving drops what the result lacks', () => {
  const s = { rows: ['region', 'gone'], columns: ['year'], values: [{ column: 'v', func: 'sum' }, { column: 'gone', func: 'max' }], scale: true };
  assert.deepEqual(resolvePivot(s, ['region', 'year', 'v']), { rows: ['region'], columns: ['year'], values: [{ column: 'v', func: 'sum' }], scale: true });
  assert.deepEqual(resolvePivot({ ...s, values: [{ column: 'gone', func: 'sum' }] }, ['region']).values, [COUNT]);
});

test('reading keeps what is valid and within the limits', () => {
  const fields = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i'];
  const r = readPivotSettings({
    rows: [...fields.slice(0, 5), 3],
    columns: ['e', ...fields.slice(5)],
    values: [{ column: 'v', func: 'median' }, { column: 'v', func: 'avg' }, { column: null, func: 'sum' }],
    scale: 'yes',
  });
  assert.deepEqual(r, { rows: ['a', 'b', 'c', 'd', 'e'], columns: ['f', 'g', 'h'], values: [{ column: 'v', func: 'avg' }], scale: false });
  assert.equal(readPivotSettings('x'), null);
  const s = { rows: ['r'], columns: [], values: [COUNT], scale: true };
  assert.deepEqual(readPivotSettings(writePivotSettings(s)), s);
});

test('reading needs at least one valid value', () => {
  assert.equal(readPivotSettings({ rows: ['r'], columns: [], values: [{ column: null, func: 'max' }] }), null);
  assert.equal(readPivotSettings({ rows: ['r'], columns: [] }), null);
  const nine = Array.from({ length: 9 }, (_, i) => ({ column: `c${i}`, func: 'sum' }));
  assert.equal(readPivotSettings({ rows: [], columns: [], values: nine }).values.length, 8);
});
