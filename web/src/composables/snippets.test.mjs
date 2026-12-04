// Tests for the editor's built-in snippets (snippets.ts): each engine gets
// its own language's set. Run: `node --test src/composables/snippets.test.mjs`
// from web/ (Node 23.6+ strips the TypeScript types itself). Not part of
// the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { NOFMT_BODY, SNIPPET_FAMILIES, builtInSnippets, snippetFamily, snippetsFor, wrapSelection } = await import('./snippets.ts');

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

// The AI proxy: its own commands, with text where the DB has a vector.
test('the Ahnlich AI proxy gets its own snippets', () => {
  const ai = { id: 'ahnlich-ai', language: 'redis', dialect: 'ahnlich-ai' };
  assert.equal(snippetFamily(ai), 'ahnlich-ai');
  assert.ok(SNIPPET_FAMILIES.includes('ahnlich-ai'));
  const set = snippetsFor(ai, []);
  assert.deepEqual(set.map((s) => s.abbr), ['ls', 'info', 'sel', 'sim', 'simw', 'key', 'pred', 'set', 'del', 'crt', 'idx']);
  assert.equal(set.find((s) => s.abbr === 'sim').body, 'GETSIMN ${2:5} WITH [${3:a text}] USING ${4:cosinesimilarity} IN ${1:store}');
  assert.match(set.find((s) => s.abbr === 'crt').body, /QUERYMODEL .* INDEXMODEL .* STOREORIGINAL/);
  for (const s of set) assert.ok(!/\$\{\d+:[^}]*\$\{/.test(s.body), s.abbr);
  // The DB's snippets stay the DB's.
  assert.ok(snippetsFor({ id: 'ahnlich', language: 'redis', dialect: 'ahnlich' }, []).some((s) => s.body.includes('[${3:0.1, 0.2, 0.3}]')));
});

test('nofmt: every SQL engine and CQL get it, others do not; it wraps a selection', () => {
  for (const d of [
    { id: 'postgres', language: 'sql', dialect: 'postgres' },
    { id: 'sqlserver', language: 'sql', dialect: 'mssql' },
    { id: 'sqlite', language: 'sql', dialect: 'sqlite' },
    { id: 'cassandra', language: 'cql', dialect: '' },
  ]) {
    const s = snippetsFor(d, []).find((x) => x.abbr === 'nofmt');
    assert.equal(s?.body, '/* sql-formatter-disable */\n${}\n/* sql-formatter-enable */', d.id);
    assert.equal(s?.wrap, true, d.id);
  }
  for (const d of [{ id: 'mongodb', language: 'json', dialect: '' }, { id: 'redis', language: 'redis', dialect: 'redis' }]) {
    assert.ok(!snippetsFor(d, []).some((x) => x.abbr === 'nofmt'), d.id);
  }
  // The selection is kept byte for byte: a `${a}` in it is text, not a field,
  // and its lines keep their indentation (tabs too).
  assert.equal(
    wrapSelection(NOFMT_BODY, "select '${a}' from t"),
    "/* sql-formatter-disable */\nselect '${a}' from t\n/* sql-formatter-enable */",
  );
  assert.equal(
    wrapSelection(NOFMT_BODY, '  select   1\n\tfrom  t'),
    '/* sql-formatter-disable */\n  select   1\n\tfrom  t\n/* sql-formatter-enable */',
  );
});
