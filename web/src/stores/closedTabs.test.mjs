// Tests for the closed-tab stack. Run: `node --test src/stores/closedTabs.test.mjs`
// from web/ (Node 23.6+ strips the TypeScript types itself). Not part of the
// app's build: nothing imports this file.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { CLOSED_MAX, closedEntry, closedKey, forgetClosedWhere, pushClosed, restoreClosed, stillThere, takeClosed } from './closedTabs.ts';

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

test('a closed tab comes back only while what it opens is still there', async () => {
  const there = {
    connection: (id) => id === 'c',
    query: async (id) => id === 'Q1',
    project: (id) => id === 'p',
    projectFile: async (_p, path) => path === 'a.sql' || path === 'n.ipynb',
    file: async (path) => path === '/x/a.ipynb',
    object: async (_c, _d, o) => o.name === 't',
  };
  const file = (path, projectId = 'p') => ({ id: 'f', kind: 'file', projectId, path, connectionId: '', database: '', preview: false });
  const nb = (o) => ({ id: 'n', kind: 'notebook', connectionId: '', database: '', preview: false, ...o });
  const obj = (name, connectionId = 'c') => ({ id: 'o', kind: 'object', connectionId, database: 'd', preview: false, object: { kind: 'table', schema: 's', name } });
  assert.equal(await stillThere(q('Q1'), there), true);
  assert.equal(await stillThere(q('Q2'), there), false);
  assert.equal(await stillThere({ ...q('Q1'), connectionId: 'gone' }, there), false);
  assert.equal(await stillThere(file('a.sql'), there), true);
  assert.equal(await stillThere(file('b.sql'), there), false);
  assert.equal(await stillThere(file('a.sql', 'gone'), there), false);
  assert.equal(await stillThere(nb({ path: '/x/a.ipynb' }), there), true);
  assert.equal(await stillThere(nb({ path: '/x/b.ipynb' }), there), false);
  assert.equal(await stillThere(nb({ projectId: 'p', projectPath: 'n.ipynb' }), there), true);
  assert.equal(await stillThere(nb({ projectId: 'p', projectPath: 'm.ipynb' }), there), false);
  assert.equal(await stillThere(obj('t'), there), true);
  assert.equal(await stillThere(obj('u'), there), false);
  assert.equal(await stillThere(obj('t', 'gone'), there), false);
});

test('the company\'s access ends: its closed tabs go, a project file stays without a base', () => {
  const obj = (conn, db, name) => ({ id: `o-${name}`, kind: 'object', connectionId: conn, database: db, preview: false, object: { kind: 'table', schema: 's', name } });
  const file = { id: 'f', kind: 'file', projectId: 'p', path: 'a.sql', connectionId: 'ent-1', database: 'sales', preview: false };
  const stack = pushClosed([], [obj('ent-1', 'sales', 'a'), obj('ent-1', 'hr', 'b'), obj('c-1', 'sales', 'mine'), q('Q1'), file, { ...q('Q2'), connectionId: 'ent-2' }]);
  // Everything of the company.
  const all = forgetClosedWhere(stack, () => true);
  assert.deepEqual(all.map((t) => t.id).sort(), ['f', 'o-mine', 't-Q1']);
  assert.equal(all.find((t) => t.id === 'f').connectionId, '');
  assert.equal(all.find((t) => t.id === 'f').database, '');
  assert.ok(!JSON.stringify(all).includes('ent-'));
  // Only one database of one connection.
  const part = forgetClosedWhere(stack, (c, d) => c === 'ent-1' && d === 'sales');
  assert.deepEqual(part.map((t) => t.id).sort(), ['f', 'o-b', 'o-mine', 't-Q1', 't-Q2']);
  assert.equal(stack.length, 6, 'the input is not changed');
});
