// Tests for a schema sync script's text as the designer and the ER diagram
// show it. Run: `node --test src/composables/syncScriptText.test.mjs` from
// web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// syncScriptText.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files.
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { syncScriptText } = await import('./syncScriptText.ts');

test("a sync script reads like the designer's", () => {
  assert.equal(syncScriptText(['CREATE TABLE a (x int)', 'ALTER TABLE b ADD c int'], ['vista v\nrecreada'], '--', 'sin cambios'),
    '-- ⚠ vista v\n--   recreada\n\nCREATE TABLE a (x int)\n\nALTER TABLE b ADD c int');
  assert.equal(syncScriptText(['A', 'B'], [], '--', 'x', 'GO'), 'A\nGO\nB');
  assert.equal(syncScriptText([], ['w'], '//', 'nada se ejecuta'), '// ⚠ w\n\n// nada se ejecuta');
  assert.equal(syncScriptText([], [], '--', 'sin cambios'), '-- sin cambios');
});

test('a warning of several lines is a comment on every line', () => {
  const xml = '<clickhouse>\n  <max_server_memory_usage>1</max_server_memory_usage>\r\n</clickhouse>';
  assert.equal(syncScriptText([], [xml], '--', 'x'),
    '-- ⚠ <clickhouse>\n--     <max_server_memory_usage>1</max_server_memory_usage>\n--   </clickhouse>\n\n-- x');
  // Whatever breaks the line, the next one starts with the marker; other
  // control characters still become '?'.
  const out = syncScriptText(['SELECT 1;'], ['a\u2028DROP TABLE t;\u0085b\rc\u000bd'], '#', 'x');
  for (const line of out.split('\n').slice(0, 4)) assert.match(line, /^# /);
  assert.match(out, /# {3}c\?d/);
});

test("a warning's blank lines never leave a marker alone", () => {
  // kdb+: a bare `/` opens a block comment that would hide the statements.
  const out = syncScriptText(['a:1', 'b:2'], ['no se acepta «x\n\n  \n\ty»'], '/', 'x');
  for (const line of out.split('\n')) assert.notEqual(line.trimEnd(), '/', JSON.stringify(out));
  assert.equal(out, '/ ⚠ no se acepta «x\n/   ?y»\n\na:1\n\nb:2');
  // A warning that is only a blank line still says something.
  assert.equal(syncScriptText([], [''], '/', 'nada'), '/ ⚠ \n\n/ nada');
});
