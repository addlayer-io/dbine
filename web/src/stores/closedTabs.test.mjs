// Tests for the closed-tab stack. Run: `node --test src/stores/closedTabs.test.mjs`
// from web/ (Node 23.6+ strips the TypeScript types itself). Not part of the
// app's build: nothing imports this file.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { CLOSED_MAX, closedEntry, closedKey, pushClosed, restoreClosed, takeClosed } from './closedTabs.ts';

const q = (id) => ({ id: `t-${id}`, kind: 'query', queryId: id, connectionId: 'c', database: 'd', preview: false });

test('only query, file, saved notebook and object tabs are kept, as permanent tabs', () => {
  assert.deepEqual(closedEntry({ ...q('Q1'), preview: true, group: 'g' }), q('Q1'));
  assert.equal(closedEntry({ id: 'n', kind: 'notebook', untitled: 2, connectionId: '', database: '', preview: false }), null);
  assert.ok(closedEntry({ id: 'n2', kind: 'notebook', path: '/x/a.ipynb', connectionId: '', database: '', preview: false }));
  assert.ok(closedEntry({ id: 'f', kind: 'file', projectId: 'p', path: 'sql/a.sql', connectionId: '', database: '', preview: true }));
  assert.equal(closedEntry({ id: 'm', kind: 'monitor', connectionId: 'c', database: '', preview: false }), null);
});

test('the stack keeps the last 20, newest last, one entry per thing', () => {
  let s = [];
  for (let i = 0; i < 25; i++) s = pushClosed(s, [q(`Q${i}`)]);
  assert.equal(s.length, CLOSED_MAX);
  assert.equal(s[0].queryId, 'Q5');
  assert.equal(s.at(-1).queryId, 'Q24');
  s = pushClosed(s, [q('Q10')]);
  assert.equal(s.filter((x) => x.queryId === 'Q10').length, 1);
  assert.equal(s.at(-1).queryId, 'Q10');
  assert.equal(takeClosed(pushClosed([], [q('A'), q('B')]), () => false).entry.queryId, 'B');
});

test('reopening skips what is open again', () => {
  const { entry, rest } = takeClosed(pushClosed([], [q('A'), q('B')]), (k) => k === closedKey(q('B')));
  assert.equal(entry.queryId, 'A');
  assert.deepEqual(rest, []);
  assert.deepEqual(takeClosed([], () => false), { entry: null, rest: [] });
});

test('a saved stack is read leniently', () => {
  assert.deepEqual(restoreClosed(undefined), []);
  assert.deepEqual(restoreClosed({ nope: 1 }), []);
  assert.deepEqual(restoreClosed([null, 3, { id: 'm', kind: 'monitor', connectionId: 'c', database: '' }, q('A')]), [q('A')]);
  assert.equal(restoreClosed(Array.from({ length: 30 }, (_, i) => q(`Q${i}`))).length, CLOSED_MAX);
});
