// Tests for "Verificar sintaxis"'s marks. Run: `node --test src/composables/serverSyntax.test.mjs`
// from web/ (Node 23.6+ strips the TypeScript types itself). Not part of the
// app's build: nothing imports this file.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findingDetail, serverFindings, shiftFindings, skippedFindings, skipReasons, stillCurrent, uncheckedStatements } from './serverSyntax.ts';

const f = (start, end, line = 1) => ({ rule: 'syntax-server', severity: 'error', start, end, line, params: { near: 'from', detail: 'x' } });

test('a check of a selection lands where the selection is', () => {
  const doc = 'select 1;\nselect a, from t';
  const out = shiftFindings([f(10, 14)], 10, doc);
  assert.equal(doc.slice(out[0].start, out[0].end), 'from');
  assert.equal(out[0].line, 2);
});

test('a mark past the end of the text stays inside it', () => {
  const out = shiftFindings([f(5, 40)], 0, 'select 1');
  assert.deepEqual([out[0].start, out[0].end], [5, 8]);
});

test('server marks leave on the next edit', () => {
  const s = { doc: 'select 1', findings: [f(0, 6)] };
  assert.equal(serverFindings(s, 'select 1').length, 1);
  assert.deepEqual(serverFindings(s, 'select 12'), []);
  assert.deepEqual(serverFindings(null, 'x'), []);
});

test("the detail is the engine's own text", () => {
  assert.equal(findingDetail({ params: { detail: 'Expected an expression, found: from' } }), 'Expected an expression, found: from');
  assert.equal(findingDetail({ params: {} }), '');
});

const unit = (text, start, kind = 'sql') => ({ text, start, end: start + text.length, kind });

test('queries and DML count as checked; DDL, blocks and the rest do not', () => {
  const units = [
    unit('select 1', 0),
    unit('WITH x AS (select 1) select * from x', 10),
    unit('(select 1) union (select 2)', 50),
    unit('insert into t values (1)', 80),
    unit('create table t (a int)', 110),
    unit('ALTER TABLE t ADD b int', 140),
    unit('drop table t', 170),
    unit('begin null; end;', 190, 'block'),
    unit('delimiter //', 210, 'client_command'),
  ];
  const left = uncheckedStatements(units, []).map((u) => u.start);
  assert.deepEqual(left, [110, 140, 170, 190]);
});

test('a statement the server marked was read, whatever it is', () => {
  const units = [unit('drop tabel t', 0), unit('create table t (a int)', 20)];
  assert.deepEqual(uncheckedStatements(units, [f(5, 10)]).map((u) => u.start), [20]);
});

const parsed = (u) => ({ start: u.start, end: u.end, line: 1 });

test('with the units the server parsed, only a statement one covers counts as verified', () => {
  const units = [
    unit('select 1', 0),
    unit('CREATE UNIQUE NONCLUSTERED INDEX ix ON t (a)', 10, 'batch'),
    unit('pragma table_info(t)', 60),
    unit('insert into t values (1)', 90),
    unit('delimiter //', 120, 'client_command'),
  ];
  // SQL Server's PARSEONLY read the index DDL; SQLite never prepares a PRAGMA.
  const checked = [parsed(units[0]), parsed(units[1]), parsed(units[3])];
  assert.deepEqual(uncheckedStatements(units, [], checked).map((u) => u.start), [60]);
});

test('with the units the server parsed, a mark outside them does not make a statement verified', () => {
  const units = [unit('select 1', 0), unit('create table t (a int)', 10)];
  assert.deepEqual(uncheckedStatements(units, [f(12, 17)], [parsed(units[0])]).map((u) => u.start), [10]);
});

test('without the units the server parsed (an older host), the guess stays', () => {
  const units = [unit('select 1', 0), unit('create table t (a int)', 10)];
  assert.deepEqual(uncheckedStatements(units, [], []).map((u) => u.start), [10]);
  assert.deepEqual(uncheckedStatements(units, []).map((u) => u.start), [10]);
});

test('a T-SQL batch is parsed whole, except CREATE or ALTER of a table or an index', () => {
  const units = [
    unit('DECLARE @n int = 1\nIF @n = 1 SELECT 1', 0, 'batch'),
    unit('create procedure p as select 1', 40, 'batch'),
    unit('create function f() returns table as return select 1 a', 300, 'batch'),
    unit('CREATE UNIQUE NONCLUSTERED INDEX ix ON t (a)', 80, 'batch'),
    unit('/* x */ alter table t add b int', 130, 'batch'),
  ];
  assert.deepEqual(uncheckedStatements(units, []).map((u) => u.start), [80, 130]);
});

test('a statement the check left out gets an info mark on its first line, with why', () => {
  const text = 'select 1;\nset noexec on\nselect 2';
  const skipped = [{ start: 10, end: text.length, line: 2, reason: 'menciona NOEXEC' }];
  const out = skippedFindings(skipped, text, (r) => `[${r}]`);
  assert.equal(out.length, 1);
  assert.deepEqual([out[0].rule, out[0].severity, out[0].line], ['syntax-skipped', 'info', 2]);
  assert.equal(text.slice(out[0].start, out[0].end), 'set noexec on');
  assert.deepEqual(out[0].params, { reason: '[menciona NOEXEC]' });
});

test('the reasons a check left statements out, each with how many', () => {
  const r = (reason) => ({ reason });
  assert.deepEqual(skipReasons([r('a'), r('b'), r('a')]), [{ reason: 'a', count: 2 }, { reason: 'b', count: 1 }]);
  assert.deepEqual(skipReasons([]), []);
});

test("a late answer belongs to the tab only with the same text, connection and database", () => {
  const asked = { doc: 'select 1', connectionId: 'c1', database: 'db' };
  assert.equal(stillCurrent(asked, { ...asked }), true);
  assert.equal(stillCurrent(asked, { ...asked, doc: 'select 12' }), false);
  assert.equal(stillCurrent(asked, { ...asked, connectionId: 'c2' }), false);
  assert.equal(stillCurrent(asked, { ...asked, database: 'other' }), false);
});
