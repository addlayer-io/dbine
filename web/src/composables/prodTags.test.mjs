// Tests for the production tag set the UI reads from the backend. Run:
// `node --test src/composables/prodTags.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { isProdTag, marksProd, setProductionTags } from './prodTags.ts';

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
