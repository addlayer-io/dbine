// Tests for the production tag set the UI reads from the backend. Run:
// `node --test src/composables/prodTags.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { isProdTag, marksProd, prodEnvironment, setProductionTags } from './prodTags.ts';

test('a tag is production by the backend list, any case and spacing', () => {
  // Fail closed: before the list arrives (or if it never does), the built-in set.
  for (const t of ['prod', 'PRD', ' Producción ']) assert.ok(isProdTag(t), t);
  assert.ok(!isProdTag('staging'));
  setProductionTags(['prod', 'production', 'prd', 'produccion', 'producción']);
  for (const t of ['PROD', ' Production ', 'Producción', 'PRODUCCIÓN']) assert.ok(isProdTag(t), t);
  for (const t of ['preprod', 'prod-eu', '']) assert.ok(!isProdTag(t), t);
});

test('only the editors are marked', () => {
  assert.ok(marksProd('query') && marksProd('file'));
  for (const k of ['object', 'notebook', 'fileDiff', 'designer']) assert.ok(!marksProd(k), k);
});

test('a database bound to a confirm_run environment is production; a binding to "" is the connection\'s own database', () => {
  const conn = { id: 'c', tags: [], config: { database: 'main' } };
  const project = (database, confirm = true) => ({
    binding: { environments: { prod: { connection_id: 'c', database } } },
    manifest: { environments: [{ name: 'prod', confirm_run: confirm }] },
  });
  assert.equal(prodEnvironment(conn, 'main', [project('main')]), true);
  assert.equal(prodEnvironment(conn, 'main', [project('')]), true);
  assert.equal(prodEnvironment(conn, '', [project('main')]), true);
  assert.equal(prodEnvironment(conn, 'otra', [project('')]), false);
  assert.equal(prodEnvironment(conn, 'MAIN', [project('main')]), false, 'names as they are');
  assert.equal(prodEnvironment(conn, 'main', [project('main', false)]), false);
  assert.equal(prodEnvironment({ ...conn, id: 'x' }, 'main', [project('main')]), false);
});
