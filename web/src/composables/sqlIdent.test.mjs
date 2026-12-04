// Tests for writing names in each SQL dialect (sqlIdent.ts). Run:
// `node --test src/composables/sqlIdent.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// The modules import their siblings without an extension, as Vite does.
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { quoteIdent, writeIdent } = await import('./sqlIdent.ts');

test('a name stays bare only where it reads back as itself', () => {
  // PostgreSQL folds bare names to lower case: anything else is quoted.
  assert.equal(writeIdent('id', 'postgres'), 'id');
  assert.equal(writeIdent('user', 'postgres'), '"user"');
  assert.equal(writeIdent('Id', 'postgres'), '"Id"');
  assert.equal(writeIdent('Orders', 'postgres'), '"Orders"');
  assert.equal(writeIdent('order items', 'postgres'), '"order items"');
  assert.equal(writeIdent('2024_sales', 'postgres'), '"2024_sales"');
  assert.equal(writeIdent('price$', 'postgres'), '"price$"');
  // Oracle, Db2 and Snowflake fold to upper case.
  assert.equal(writeIdent('ID', 'oracle'), 'ID');
  assert.equal(writeIdent('id', 'oracle'), '"id"');
  assert.equal(writeIdent('LEVEL', 'oracle'), '"LEVEL"');
  assert.equal(writeIdent('CUSTOMER_ID', 'snowflake'), 'CUSTOMER_ID');
  // Engines that keep the case as written leave it alone.
  assert.equal(writeIdent('OrderId', 'mssql'), 'OrderId');
  assert.equal(writeIdent('OrderId', 'mysql'), 'OrderId');
  // CQL folds to lower case like PostgreSQL.
  assert.equal(writeIdent('userId', 'cql'), '"userId"');
});

test('reserved words are quoted in every dialect', () => {
  for (const d of ['postgres', 'mysql', 'mssql', 'oracle', 'sqlite', 'standard', 'bigquery']) {
    assert.notEqual(writeIdent('select', d), 'select', d);
    assert.notEqual(writeIdent('order', d), 'order', d);
  }
  assert.equal(writeIdent('key', 'mysql'), '`key`');
  assert.equal(writeIdent('name', 'postgres'), 'name');
});

test("each dialect's quotes, with the quote inside escaped", () => {
  assert.equal(quoteIdent('a"b', 'postgres'), '"a""b"');
  assert.equal(quoteIdent('My Table', 'mssql'), '[My Table]');
  assert.equal(quoteIdent('a]b', 'sybase'), '[a]]b]');
  assert.equal(quoteIdent('a`b', 'mysql'), '`a``b`');
  assert.equal(quoteIdent('a`b', 'databricks'), '`a``b`');
  // GoogleSQL and ClickHouse read backslash escapes inside backticks.
  assert.equal(quoteIdent('a`b\\c', 'bigquery'), '`a\\`b\\\\c`');
  assert.equal(quoteIdent('a`b\\c', 'spanner'), '`a\\`b\\\\c`');
  assert.equal(quoteIdent('a`b\\c', 'clickhouse'), '`a\\`b\\\\c`');
  // Elsewhere a backslash is an ordinary character.
  assert.equal(quoteIdent('a\\b', 'postgres'), '"a\\b"');
  assert.equal(quoteIdent('x', 'cql'), '"x"');
  assert.equal(quoteIdent('x', ''), '"x"');
});

test('on the shared standard dialect the driver says how bare names fold', () => {
  // Firebird and SAP HANA fold to upper case: `Id` must stay quoted.
  assert.equal(writeIdent('Id', 'standard', 'firebird'), '"Id"');
  assert.equal(writeIdent('ID', 'standard', 'firebird'), 'ID');
  assert.equal(writeIdent('Id', 'standard', 'hana'), '"Id"');
  assert.equal(writeIdent('CLIENTES', 'standard', 'hana'), 'CLIENTES');
  // Other engines on it don't fold (DuckDB, Trino are case-insensitive).
  assert.equal(writeIdent('Id', 'standard', 'duckdb'), 'Id');
  assert.equal(writeIdent('Id', 'standard'), 'Id');
  // Phoenix folds up; Informix and GBase 8s fold down.
  assert.equal(writeIdent('Id', 'phoenix'), '"Id"');
  assert.equal(writeIdent('ID', 'phoenix'), 'ID');
  assert.equal(writeIdent('Id', 'informix'), '"Id"');
  assert.equal(writeIdent('id', 'informix'), 'id');
});

test('a star on Firebird keeps a mixed-case column quoted', async () => {
  const { nameTree } = await import('./sqlCompletion.ts');
  const { expandStar } = await import('./starExpansion.ts');
  const tree = nameTree({ Orders: ['Id', 'TOTAL'] });
  const sql = 'SELECT * FROM "Orders"';
  assert.equal(expandStar(sql, 8, tree, (n) => writeIdent(n, 'standard', 'firebird')).insert, '"Id", TOTAL');
});
