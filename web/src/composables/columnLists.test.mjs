// Tests for the INSERT and UPDATE column lists (columnLists.ts). Run:
// `node --test src/composables/columnLists.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { columnListAt, insertSnippet, updateSnippet, writableColumns } = await import('./columnLists.ts');

const col = (name, flags = {}) => ({ name, type: 'int', key: false, identity: false, generated: false, ...flags });
const T = {
  schema: null, name: 't', foreignKeys: [],
  columns: [col('id', { key: true, identity: true }), col('name'), col('total', { generated: true }), col('created')],
};
const q = (l) => `"${l}"`;

test('the slots: right after the table of INSERT INTO, right after SET', () => {
  assert.deepEqual(columnListAt('INSERT INTO sales.orders '), { kind: 'insert', table: ['sales', 'orders'] });
  assert.deepEqual(columnListAt('insert ignore into "Order Items"\n'), { kind: 'insert', table: ['Order Items'] });
  assert.deepEqual(columnListAt('INSERT OR REPLACE INTO t '), { kind: 'insert', table: ['t'] });
  assert.equal(columnListAt('INSERT INTO t ('), null);
  assert.equal(columnListAt('INSERT INTO t'), null);
  assert.deepEqual(columnListAt('UPDATE t x SET '), { kind: 'update', table: ['t'] });
  assert.deepEqual(columnListAt('UPDATE dbo.t AS x\nSET '), { kind: 'update', table: ['dbo', 't'] });
  assert.deepEqual(columnListAt('UPDATE t SET '), { kind: 'update', table: ['t'] });
  assert.equal(columnListAt('UPDATE t SET a = 1, '), null);
});

test('identity and computed columns stay out', () => {
  assert.deepEqual(writableColumns(T).map((c) => c.name), ['name', 'created']); // id identity, total generated
});

test('the snippets', () => {
  assert.equal(insertSnippet(writableColumns(T), q), '(name, created) VALUES (${name}, ${created})');
  assert.equal(updateSnippet(writableColumns(T), q), 'name = ${}, created = ${}');
  assert.equal(insertSnippet([col('Order Date'), col('a{b}')], q), '("Order Date", "a\\{b\\}") VALUES (${Order Date}, ${a\\{b\\}})');
  assert.equal(updateSnippet([col('Order Date')], q), '"Order Date" = ${}');
});
