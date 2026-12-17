// Tests for the names offered in the HTTP consoles (consoleCompletion.ts):
// where each engine's request names an index, a collection or a database.
// Run: `node --test src/composables/consoleCompletion.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { EditorState } = await import('@codemirror/state');
const { CompletionContext } = await import('@codemirror/autocomplete');
const { consoleNameCompletion } = await import('./consoleCompletion.ts');

const OBJECTS = ['products', 'orders', 'my docs'];
const DATABASES = ['shop', 'logs'];

/** `‸` marks the cursor. */
function at(driver, text, objects = OBJECTS, databases = DATABASES) {
  const pos = text.indexOf('‸');
  assert.ok(pos >= 0, 'no cursor');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  const ctx = new CompletionContext(EditorState.create({ doc }), pos, false);
  return consoleNameCompletion(ctx, driver, { objects, databases });
}
const labels = (r) => (r ? r.options.map((o) => o.label) : null);

test('Elasticsearch and OpenSearch: the index right after the method', () => {
  for (const driver of ['elasticsearch', 'opensearch', 'opendistro']) {
    assert.deepEqual(labels(at(driver, 'GET /‸')), OBJECTS, driver);
    const r = at(driver, 'POST /prod‸');
    assert.equal(r.from, 6);
    assert.ok(r.validFor.test('produ'));
    assert.ok(!r.validFor.test('a/b'));
    // Lower case, no leading slash, after a first request and its body.
    assert.deepEqual(labels(at(driver, 'get ‸')), OBJECTS);
    assert.deepEqual(labels(at(driver, 'GET /a/_search\n{"query": {}}\n\nPUT /‸')), OBJECTS);
    // A list of indices.
    assert.equal(at(driver, 'GET /products,ord‸').from, 14);
  }
});

test('Elasticsearch: no names in an API path, a later segment or the body', () => {
  for (const text of ['GET /_‸', 'GET /_cat/‸', 'GET /products/‸', 'GET /products/_doc/‸', 'GET /p?pretty‸', '{"index": "‸', 'GET /products\n{"a": "‸']) {
    assert.equal(at('elasticsearch', text), null, text);
  }
});

test('Solr: the collection after /solr/', () => {
  assert.deepEqual(labels(at('solr', 'GET /solr/‸')), OBJECTS);
  assert.equal(at('solr', 'GET /solr/pro‸').from, 10);
  assert.deepEqual(labels(at('solr', 'POST /api/collections/‸')), OBJECTS);
  for (const text of ['GET /‸', 'GET /solr/products/‸', 'GET /solr/products/select?q=‸']) {
    assert.equal(at('solr', text), null, text);
  }
});

test('Qdrant and Chroma: the collection after /collections/', () => {
  for (const driver of ['qdrant', 'chroma']) {
    assert.deepEqual(labels(at(driver, 'POST /collections/‸')), OBJECTS, driver);
    assert.equal(at(driver, 'GET /collections/pro‸').from, 17);
    assert.equal(at(driver, 'GET /‸'), null);
    assert.equal(at(driver, 'POST /collections/docs/points/‸'), null);
  }
});

test('Pinecone: the index after /indexes/', () => {
  assert.deepEqual(labels(at('pinecone', 'POST /indexes/‸')), OBJECTS);
  assert.equal(at('pinecone', 'GET /indexes/mo‸').from, 13);
  assert.equal(at('pinecone', 'GET /collections/‸'), null);
});

test('a name that is not a plain path segment goes in encoded', () => {
  const r = at('chroma', 'POST /collections/‸');
  assert.equal(r.options.find((o) => o.label === 'my docs').apply, 'my%20docs');
  assert.equal(r.options.find((o) => o.label === 'orders').apply, undefined);
});

test('Milvus: the collection in the body\'s collectionName', () => {
  assert.deepEqual(labels(at('milvus', 'POST /v2/vectordb/entities/query\n{"collectionName": "‸')), OBJECTS);
  assert.deepEqual(labels(at('milvus', 'POST /v2/vectordb/entities/query\n{\n  "collectionName" : "ord‸"\n}')), OBJECTS);
  assert.equal(at('milvus', '{"collectionName": "ord‸').from, 20);
  // A quote in a name is escaped for JSON.
  assert.equal(at('milvus', '{"collectionName": "‸', ['say "hi"']).options[0].apply, 'say \\"hi\\"');
  for (const text of ['POST /v2/vectordb/‸', '{"dbName": "‸', '{"collectionName": "a", "x": "‸', '{"collectionName": ‸']) {
    assert.equal(at('milvus', text), null, text);
  }
});

test('CouchDB: the database right after the method', () => {
  const r = at('couchdb', 'POST /‸');
  assert.deepEqual(labels(r), DATABASES);
  assert.equal(r.names, 'databases');
  assert.equal(at('couchdb', 'GET /sh‸').from, 5);
  for (const text of ['GET /_‸', 'GET /_all_dbs‸', 'GET /shop/‸', 'GET /shop/_find‸']) {
    assert.equal(at('couchdb', text), null, text);
  }
});

test('the slot reached with no names yet: empty, so the editor asks for them', () => {
  const r = at('qdrant', 'POST /collections/‸', []);
  assert.deepEqual(r.options, []);
  assert.equal(r.names, 'objects');
});

test('other engines and other lines: nothing', () => {
  assert.equal(at('mongodb', 'GET /‸'), null);
  assert.equal(at('elasticsearch', 'SELECT * FROM ‸'), null);
  assert.equal(at('elasticsearch', '# GET /‸'), null);
});

test('Faiss: the index after a command that takes one', () => {
  assert.deepEqual(labels(at('faiss', 'search ‸')), OBJECTS);
  assert.deepEqual(labels(at('faiss', 'info ‸')), OBJECTS);
  assert.deepEqual(labels(at('faiss', '# a comment\nRANGE_SEARCH do‸')), OBJECTS);
  assert.equal(at('faiss', 'search do‸').from, 7);
  assert.deepEqual(labels(at('faiss', 'drop ‸')), OBJECTS);
  for (const text of ['create ‸', 'list ‸', 'search docs ‸', 'search docs {"k": ‸', 'restore ‸', '‸', 'sea‸', '# search ‸']) {
    assert.equal(at('faiss', text), null, text);
  }
});
