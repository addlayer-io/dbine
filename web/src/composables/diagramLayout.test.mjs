// Tests for a saved ER diagram's layout document. Run: `node --test
// src/composables/diagramLayout.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  changedElsewhere, emptyLayout, keyOf, mergePositions, noteList, noteMap, placeNew, positionList, positionMap, readLayout, refOf, uniqueName, visibleTables,
} from './diagramLayout.ts';

test('a saved layout reads back, and a damaged one reads as the whole database', () => {
  const raw = {
    version: 1,
    tables: [{ schema: 'public', name: 'a' }, { schema: 'public', name: 'a' }, { schema: null, name: 'b' }, { name: '' }],
    positions: [{ schema: 'public', name: 'a', x: 10.4, y: -20 }, { schema: null, name: 'b', x: 'x', y: 0 }, { schema: null, name: 'c', x: Infinity, y: 1 }],
    view: { k: 9, x: 5, y: 6 },
    notes: [{ schema: 'public', name: 'a', text: ' pagos ' }, { schema: null, name: 'b', text: '   ' }],
  };
  assert.deepEqual(readLayout(raw), {
    version: 1,
    tables: [{ schema: 'public', name: 'a' }, { schema: null, name: 'b' }],
    positions: [{ schema: 'public', name: 'a', x: 10, y: -20 }],
    view: { k: 2.5, x: 5, y: 6 },
    notes: [{ schema: 'public', name: 'a', text: ' pagos ' }],
  });
  for (const bad of [null, 'x', [], 42, { tables: 'all', view: { k: NaN, x: 0, y: 0 } }]) assert.deepEqual(readLayout(bad), emptyLayout());
});

test('positions and notes go by table key and back', () => {
  const l = readLayout({ positions: [{ schema: null, name: 'b', x: 1, y: 2 }, { schema: 's', name: 'a', x: 3, y: 4 }], notes: [{ schema: 's', name: 'a', text: 'n' }] });
  assert.deepEqual(positionMap(l), { [keyOf(null, 'b')]: { x: 1, y: 2 }, [keyOf('s', 'a')]: { x: 3, y: 4 } });
  assert.deepEqual(positionList(positionMap(l)), [{ schema: null, name: 'b', x: 1, y: 2 }, { schema: 's', name: 'a', x: 3, y: 4 }]);
  assert.deepEqual(noteList({ ...noteMap(l), [keyOf(null, 'z')]: '  ' }), [{ schema: 's', name: 'a', text: 'n' }]);
  assert.deepEqual(refOf(keyOf(null, 'b')), { schema: null, name: 'b' });
});

test('a new name never repeats one of the database', () => {
  assert.equal(uniqueName([], 'Diagrama'), 'Diagrama');
  assert.equal(uniqueName(['Diagrama', 'Diagrama 2'], 'Diagrama'), 'Diagrama 3');
  assert.equal(uniqueName(['diagrama'], 'Diagrama'), 'Diagrama 2');
});

test('new cards go under what is placed, or where asked, and wrap at 2400', () => {
  const placed = [{ x: 100, y: 0, w: 200, h: 300 }, { x: 400, y: 50, w: 200, h: 450 }];
  assert.deepEqual(placeNew(placed, [{ key: 'a', w: 200, h: 100 }, { key: 'b', w: 250, h: 80 }]), { a: { x: 100, y: 590 }, b: { x: 332, y: 590 } });
  assert.deepEqual(placeNew([], [{ key: 'a', w: 200, h: 100 }]), { a: { x: 0, y: 0 } });
  assert.deepEqual(placeNew(placed, [{ key: 'a', w: 200, h: 100 }], { x: 7.6, y: 8.2 }), { a: { x: 8, y: 8 } });
  const p = placeNew([], Array.from({ length: 8 }, (_, i) => ({ key: `t${i}`, w: 300, h: 100 + i })));
  assert.deepEqual([p.t6, p.t7], [{ x: 1992, y: 0 }, { x: 0, y: 138 }]);
});

test('a diagram shows all its tables or the ones it names', () => {
  const t = [{ schema: 'public', name: 'a' }, { schema: null, name: 'b' }, { schema: 'public', name: 'c' }];
  assert.equal(visibleTables(t, null), t);
  assert.deepEqual(visibleTables(t, [{ schema: 'public', name: 'c' }, { schema: null, name: 'b' }, { schema: 'x', name: 'a' }]), [t[1], t[2]]);
});

test('a layout keeps the places of the cards it hides, and forgets tables the database no longer has', () => {
  const saved = { [keyOf('s', 'a')]: { x: 1, y: 1 }, [keyOf('s', 'b')]: { x: 2, y: 2 }, [keyOf('s', 'gone')]: { x: 3, y: 3 } };
  const shown = { [keyOf('s', 'a')]: { x: 10, y: 10 }, [keyOf('s', 'new')]: { x: 5, y: 5 } };
  const known = new Set([keyOf('s', 'a'), keyOf('s', 'b'), keyOf('s', 'new')]);
  assert.deepEqual(mergePositions(saved, shown, known),
    { [keyOf('s', 'a')]: { x: 10, y: 10 }, [keyOf('s', 'b')]: { x: 2, y: 2 }, [keyOf('s', 'new')]: { x: 5, y: 5 } });
});

test('a saved diagram changed in another window or device is read again, unless it is what this tab has', () => {
  const mine = readLayout({ version: 1, positions: [{ schema: null, name: 'a', x: 1, y: 1 }] });
  const stored = (updated_at, layout) => ({ id: 'd', connection_id: 'c', database: 'db', name: 'n', layout, created_at: 't0', updated_at });
  assert.equal(changedElsewhere('t1', stored('t1', { version: 1, positions: [{ schema: null, name: 'a', x: 9, y: 9 }] }), mine), false, 'same date: ours');
  assert.equal(changedElsewhere('t1', stored('t2', { version: 1, positions: [{ schema: null, name: 'a', x: 1, y: 1 }] }), mine), false, 'same layout');
  assert.equal(changedElsewhere('t1', stored('t2', { version: 1, positions: [{ schema: null, name: 'a', x: 9, y: 9 }] }), mine), true);
});
