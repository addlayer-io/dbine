// Tests for a saved ER diagram's layout document. Run: `node --test
// src/composables/diagramLayout.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  emptyLayout, keyOf, noteList, noteMap, positionList, positionMap, readLayout, refOf, uniqueName,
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
