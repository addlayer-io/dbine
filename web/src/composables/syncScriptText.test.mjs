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
    '-- ⚠ vista v?recreada\n\nCREATE TABLE a (x int)\n\nALTER TABLE b ADD c int');
  assert.equal(syncScriptText(['A', 'B'], [], '--', 'x', 'GO'), 'A\nGO\nB');
  assert.equal(syncScriptText([], ['w'], '//', 'nada se ejecuta'), '// ⚠ w\n\n// nada se ejecuta');
  assert.equal(syncScriptText([], [], '--', 'sin cambios'), '-- sin cambios');
});
