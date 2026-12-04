// Tests for the production tag set the UI reads from the backend. Run:
// `node --test src/composables/prodTags.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { isProdTag, setProductionTags } from './prodTags.ts';

test('a tag is production by the backend list, any case and spacing', () => {
  assert.equal(isProdTag('prod'), false); // nothing before the list arrives
  setProductionTags(['prod', 'production', 'prd', 'produccion', 'producción']);
  for (const t of ['PROD', ' Production ', 'Producción', 'PRODUCCIÓN']) assert.ok(isProdTag(t), t);
  for (const t of ['preprod', 'prod-eu', '']) assert.ok(!isProdTag(t), t);
});
