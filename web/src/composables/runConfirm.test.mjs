// Tests for the editor's run confirmation (destructive statements and
// production). Run: `node --test src/composables/runConfirm.test.mjs` from web/.
// Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { asksChanges, confirmRows, forgetQuiet, joinStatements, keepsQuiet, quietKey, syncConfirmItems, syncRunOutcome } from './runConfirm.ts';

test('rows quote the first line of each statement and say why a destructive one is', () => {
  const script = '-- café\ninsert into t values (1);\ndrop table u\n  cascade';
  const items = [
    { keyword: 'INSERT', start: 8, end: 32, line: 2, destructive: false },
    { keyword: 'DROP', start: 34, end: 56, line: 3, destructive: true },
  ];
  const rows = confirmRows(script, items, 10);
  assert.deepEqual(rows.map((r) => [r.line, r.text, r.more, r.reason]), [[12, 'insert into t values (1)', false, null], [13, 'drop table u', true, 'drop']]);
  assert.equal(confirmRows('update t set a = 1', [{ keyword: 'UPDATE', start: 0, end: 18, line: 1, destructive: true }], null)[0].reason, 'noWhere');
  assert.equal(confirmRows('truncate t', [{ keyword: 'TRUNCATE', start: 0, end: 10, line: 1, destructive: true }], null)[0].reason, 'truncate');
  // A long first line is cut at 160 characters.
  const long = `select ${'x'.repeat(300)}`;
  const cut = confirmRows(long, [{ keyword: 'SELECT', start: 0, end: long.length, line: 1, destructive: false }], null)[0];
  assert.equal(cut.text.length, 161);
  assert.ok(cut.text.endsWith('…'));
});

test('production asks unless the tab is quiet or its environment already asked', () => {
  assert.equal(asksChanges({ prod: true, quiet: false, envAsked: false }), true);
  assert.equal(asksChanges({ prod: true, quiet: true, envAsked: false }), false);
  assert.equal(asksChanges({ prod: true, quiet: false, envAsked: true }), false);
  assert.equal(asksChanges({ prod: false, quiet: false, envAsked: false }), false);
});

test('"don\'t ask again" is per tab, connection and database, and only kept on Run', () => {
  const quiet = new Set([quietKey('t1', 'c1', 'ventas')]);
  assert.ok(quiet.has(quietKey('t1', 'c1', 'ventas')));
  assert.ok(!quiet.has(quietKey('t1', 'c1', 'compras')), 'another database asks again');
  assert.ok(!quiet.has(quietKey('t1', 'c2', 'ventas')), 'another connection asks again');
  assert.ok(!quiet.has(quietKey('t2', 'c1', 'ventas')), 'another tab asks');
  assert.equal(keepsQuiet('production', true, true), true);
  assert.equal(keepsQuiet('production', false, true), false, 'Cancel or Esc never keeps it');
  assert.equal(keepsQuiet('destructive', true, true), false);
  assert.equal(keepsQuiet('production', true, false), false);
  quiet.add(quietKey('t1', 'c1', 'compras'));
  quiet.add(quietKey('t10', 'c1', 'ventas'));
  forgetQuiet(quiet, 't1');
  assert.deepEqual([...quiet], [quietKey('t10', 'c1', 'ventas')]);
});

test('sync confirmation rows follow the joined script', () => {
  const statements = ['CREATE TABLE a (x int)', 'DROP TABLE b\n-- más', 'ALTER TABLE c ADD d int'];
  const items = [{ index: 0, keyword: 'CREATE', destructive: false }, { index: 1, keyword: 'DROP', destructive: true }, { index: 2, keyword: 'ALTER', destructive: false }];
  assert.equal(joinStatements(statements, 'GO'), 'CREATE TABLE a (x int)\nGO\nDROP TABLE b\n-- más\nGO\nALTER TABLE c ADD d int');
  const rows = confirmRows(joinStatements(statements, 'GO'), syncConfirmItems(statements, 'GO', items), null);
  assert.deepEqual(rows.map((r) => [r.line, r.text, r.more, r.reason]), [[1, 'CREATE TABLE a (x int)', false, null], [3, 'DROP TABLE b', true, 'drop'], [6, 'ALTER TABLE c ADD d int', false, null]]);
  assert.deepEqual(syncConfirmItems(statements, '', items).map((i) => i.line), [1, 3, 6]);
  assert.equal(joinStatements(statements, ''), 'CREATE TABLE a (x int)\n\nDROP TABLE b\n-- más\n\nALTER TABLE c ADD d int');
  // An index the script doesn't have is left out.
  assert.equal(syncConfirmItems(statements, '', [{ index: 7, keyword: 'DROP', destructive: true }]).length, 0);
});

test('a sync that asked about production ran nothing: it is never done', () => {
  const ask = [{ index: 0, keyword: 'DROP', destructive: true }];
  assert.equal(syncRunOutcome({ done: 0, failed: null, needs_confirmation: ask }), 'confirm');
  assert.equal(syncRunOutcome({ done: 0, failed: null, needs_confirmation: [] }), 'done');
  assert.equal(syncRunOutcome({ done: 1, failed: [1, 'x'] }), 'failed');
  assert.equal(syncRunOutcome({ done: 2, failed: null }), 'done');
});
