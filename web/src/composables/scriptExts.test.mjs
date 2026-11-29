// Tests for script files' extensions (scriptExts.ts): which ones open as
// scripts, the editor's language and dialect for each, and which engines
// they fit. Run: `node --test src/composables/scriptExts.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { SCRIPT_EXTS, dialectForExt, extFitsDriver, extOf, isScriptFile, languageForExt } = await import('./scriptExts.ts');

const ahnlich = { id: 'ahnlich', language: 'redis', dialect: 'ahnlich' };
const ai = { id: 'ahnlich-ai', language: 'redis', dialect: 'ahnlich-ai' };
const redis = { id: 'redis', language: 'redis', dialect: 'redis' };
const kdb = { id: 'kdb', language: 'redis', dialect: 'q' };

test('Ahnlich and its AI proxy have their own script extensions', () => {
  for (const ext of ['ahnlich', 'ahnlich-ai']) assert.ok(SCRIPT_EXTS.includes(ext), ext);
  assert.equal(extOf('/x/búsquedas.ahnlich-ai'), 'ahnlich-ai');
  assert.ok(isScriptFile('/x/a.AHNLICH'));
  // The editor reads them with the Redis highlighting, as their own dialect.
  assert.equal(languageForExt('ahnlich'), 'redis');
  assert.equal(languageForExt('ahnlich-ai'), 'redis');
  assert.equal(dialectForExt('ahnlich'), 'ahnlich');
  assert.equal(dialectForExt('ahnlich-ai'), 'ahnlich-ai');
  assert.equal(dialectForExt('q'), 'q');
  assert.equal(dialectForExt('redis'), '');
  // Each fits its own engine only; a Redis script doesn't fit Ahnlich.
  assert.ok(extFitsDriver('ahnlich', ahnlich) && !extFitsDriver('ahnlich', ai) && !extFitsDriver('ahnlich', redis));
  assert.ok(extFitsDriver('ahnlich-ai', ai) && !extFitsDriver('ahnlich-ai', ahnlich));
  assert.ok(extFitsDriver('redis', redis) && !extFitsDriver('redis', ahnlich) && !extFitsDriver('redis', ai) && !extFitsDriver('redis', kdb));
  assert.ok(extFitsDriver('q', kdb) && extFitsDriver('txt', ai));
});
