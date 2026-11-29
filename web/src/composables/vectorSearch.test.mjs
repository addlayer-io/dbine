// "Buscar similares": searchable columns, the cell's query vector, the index's
// metric and the request. Run: `node --test src/composables/vectorSearch.test.mjs`
// from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { cellQuery, indexMetric, parseSparse, searchableColumns, similarRequest, SIMILAR_K, tableHints, keywordFields } from './vectorSearch.ts';

const spec = (over = {}) => ({ sparse: false, server_text: false, fusions: [], metrics: ['cosine', 'l2'], threshold: true, filters: true, max_k: 0, ...over });
const dense = { name: 'v', type_name: 'vector(3)', vector: { dims: 3, element: 'f32' } };
const sparse = { name: 's', type_name: 'sparsevec(5)', vector: { dims: 5, element: 'f32', sparse: true } };
const plain = { name: 'id', type_name: 'int4' };

test('only vector columns search, sparse ones where the engine can', () => {
  assert.deepEqual(searchableColumns([plain, dense, sparse], spec()), [1]);
  assert.deepEqual(searchableColumns([plain, dense, sparse], spec({ sparse: true })), [1, 2]);
  assert.deepEqual(searchableColumns([dense], null), []);
});

test('a cell gives its vector; NULL or text gives none', () => {
  assert.deepEqual(cellQuery(dense, '[1,2.5,-3]'), { kind: 'dense', values: [1, 2.5, -3] });
  assert.equal(cellQuery(dense, null), null);
  assert.equal(cellQuery(dense, 'abc'), null);
  assert.equal(cellQuery(plain, '[1]'), null);
  assert.deepEqual(cellQuery(sparse, '{1:0.5,4:2}/5'), { kind: 'sparse', indices: [0, 3], values: [0.5, 2], dims: 5 });
});

test('sparse text: pgvector one-based or JSON zero-based', () => {
  assert.deepEqual(parseSparse('{2:1}/7'), { indices: [1], values: [1], dims: 7 });
  assert.deepEqual(parseSparse('{"indices":[0,3],"values":[0.5,2]}'), { indices: [0, 3], values: [0.5, 2], dims: null });
  assert.equal(parseSparse('{0:1}/3'), null);
  assert.equal(parseSparse('{}/3'), null);
  assert.equal(parseSparse('{"indices":[1],"values":[]}'), null);
  assert.deepEqual(parseSparse('{"3":2,"0":0.5}'), { indices: [0, 3], values: [0.5, 2], dims: null });
  assert.equal(parseSparse('{"a":1}'), null);
});

test('the metric of the column\'s vector index, when the query can pick it', () => {
  const table = { name: 't', indexes: [
    { name: 'ix_other', columns: ['w'], unique: false, kind: 'hnsw', filter: null, vector: { metric: 'ip' } },
    { name: 'ix_v', columns: ['V'], unique: false, kind: 'hnsw', filter: null, vector: { metric: 'l2' } },
  ] };
  assert.equal(indexMetric(table, 'v', spec()), 'l2');
  assert.equal(indexMetric(table, 'w', spec()), null, 'ip is not offered');
  assert.equal(indexMetric(table, 'v', spec({ metrics: [] })), null, 'the index fixes it');
  assert.equal(indexMetric(undefined, 'v', spec()), null);
});

test('the request keeps k within the engine\'s limit', () => {
  const q = { kind: 'dense', values: [1] };
  assert.deepEqual(similarRequest('v', q, 'l2', spec()), { column: 'v', query: q, k: SIMILAR_K, metric: 'l2' });
  assert.equal(similarRequest('v', q, null, spec({ max_k: 5 })).k, 5);
});

test('the table tells the request its vector index and columns', () => {
  const table = { name: 't', columns: [{ name: 'id' }, { name: 'v' }], indexes: [
    { name: 'pk', columns: ['id'], unique: true, kind: 'btree', filter: null },
    { name: 'ix_v', columns: ['v'], unique: false, kind: 'hnsw', filter: null, vector: { algorithm: 'hnsw', metric: 'l2' } },
  ] };
  assert.deepEqual(tableHints({ ...table, columns: [{ name: 'id', data_type: 'int4' }, { name: 'v', data_type: 'vector(3)' }] }, 'V'),
    { index: { name: 'ix_v', metric: 'l2', algorithm: 'hnsw' }, columns: ['id', 'v'], column_types: ['int4', 'vector(3)'] });
  assert.deepEqual(tableHints(undefined, 'v'), { index: null, columns: [], column_types: [] });
});

test('keywords search text fields and sparse vectors, not the searched vector', () => {
  const table = { name: 't', columns: [
    { name: 'id', data_type: 'integer' }, { name: 'title', data_type: 'text' }, { name: 'v', data_type: 'vector(3)' },
    { name: 'bm25', data_type: 'sparse vector' }, { name: 'tag', data_type: 'varchar(20)' },
  ] };
  assert.deepEqual(keywordFields(table, 'v'), ['title', 'bm25', 'tag']);
});
