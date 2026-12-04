// A driver's family as the manifest gives it: `family_exact` when this build
// knows it, `family` otherwise.
// Run: `node --test src/api/driverFamily.test.mjs` from web/.
// Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { withExactFamily } from './driverFamily.ts';

test('a vector engine reads as vector', () => {
  const d = withExactFamily({ id: 'qdrant', family: 'search', family_exact: 'vector' });
  assert.equal(d.family, 'vector');
  assert.equal(d.id, 'qdrant');
});

test('a family older apps know comes alone', () => {
  const d = { id: 'postgres', family: 'relational' };
  assert.equal(withExactFamily(d), d);
});

test('an exact family this build does not know keeps the fallback', () => {
  assert.equal(withExactFamily({ id: 'x', family: 'search', family_exact: 'quantum' }).family, 'search');
});

test('an old host (no family_exact) keeps its family', () => {
  assert.equal(withExactFamily({ id: 'qdrant', family: 'search' }).family, 'search');
});
