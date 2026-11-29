// Tests for the editor's built-in snippets (snippets.ts): each engine gets
// its own language's set. Run: `node --test src/composables/snippets.test.mjs`
// from web/ (Node 23.6+ strips the TypeScript types itself). Not part of
// the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { SNIPPET_FAMILIES, builtInSnippets, snippetFamily, snippetsFor } = await import('./snippets.ts');

// Ahnlich's editor speaks the command language of ahnlich-cli, shown with
// the Redis highlighting (`language: 'redis'`): its snippets are its own.
const ahnlich = { id: 'ahnlich', language: 'redis', dialect: 'ahnlich' };
const redis = { id: 'redis', language: 'redis', dialect: 'redis' };

test('Ahnlich gets its own snippets, not Redis ones', () => {
  assert.equal(snippetFamily(ahnlich), 'ahnlich');
  assert.ok(SNIPPET_FAMILIES.includes('ahnlich'));
  const set = snippetsFor(ahnlich, []);
  const abbrs = set.map((s) => s.abbr);
  assert.deepEqual(abbrs, ['ls', 'info', 'sel', 'sim', 'simw', 'key', 'pred', 'set', 'del', 'delp', 'crt', 'idx', 'hnsw']);
  const firstWords = new Set(set.map((s) => s.body.split(/\s/)[0]));
  for (const w of ['GET', 'HGETALL', 'HSET', 'SCAN', 'DEL', 'TTL', 'LRANGE', 'ZRANGE']) assert.ok(!firstWords.has(w), w);
  for (const s of set) {
    // Every command is one of Ahnlich's.
    assert.match(s.body, /^(LISTSTORES|INFOSERVER|LISTSTOREENTRIES|GETSIMN|GETKEY|GETPRED|SET|DELKEY|DELPRED|CREATESTORE|CREATEPREDINDEX|CREATENONLINEARALGORITHMINDEX)\b/, s.abbr);
    // CodeMirror's templates: no field inside another.
    assert.ok(!/\$\{\d+:[^}]*\$\{/.test(s.body), s.abbr);
  }
  // A search names its store, its vector and its algorithm.
  assert.equal(set.find((s) => s.abbr === 'sim').body, 'GETSIMN ${2:5} WITH [${3:0.1, 0.2, 0.3}] USING ${4:cosinesimilarity} IN ${1:store}');
  assert.deepEqual(builtInSnippets('ahnlich').map((s) => s.abbr), abbrs);
  // Redis keeps its set.
  assert.equal(snippetFamily(redis), 'redis');
  assert.ok(snippetsFor(redis, []).some((s) => s.abbr === 'hgetall'));
  // A user snippet for Ahnlich replaces the built-in one.
  const mine = snippetsFor(ahnlich, [{ abbr: 'sel', family: 'ahnlich', body: 'LISTSTOREENTRIES docs LIMIT 5' }]);
  assert.equal(mine.filter((s) => s.abbr === 'sel').length, 1);
  assert.equal(mine[0].body, 'LISTSTOREENTRIES docs LIMIT 5');
});
