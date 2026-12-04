// Tests for the table metadata completion reads (completionMeta.ts). Run:
// `node --test src/composables/completionMeta.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { isGenerated, isIdentity, mergeMeta, metaFromColumns, metaFromSchema, metaIndex, schemaWanted } = await import('./completionMeta.ts');

const col = (name, data_type, extra = {}) => ({
  name, data_type, nullable: true, default_value: null, auto_increment: false, comment: null, options: {}, ...extra,
});
const fk = (columns, ref_table, ref_columns, ref_schema = null) => ({
  name: `fk_${columns.join('_')}`, columns, ref_schema, ref_table, ref_columns, on_delete: null, on_update: null,
});
const table = (schema, name, columns, primaryKey, foreignKeys = []) => ({
  kind: 'table', schema, name, columns, primary_key: primaryKey ? { name: null, columns: primaryKey } : null,
  foreign_keys: foreignKeys, indexes: [], comment: null, options: {},
});

const ORDERS_SCHEMA = table('public', 'orders', [
  col('id', 'bigint', { auto_increment: true }), col('customer_id', 'bigint'), col('total', 'numeric(10,2)'),
], ['id'], [fk(['customer_id'], 'customers', ['id'])]);
// The columns store's view of the same table (another spelling) and of one
// that database_schema didn't give.
const info = (name, data_type, extra = {}) => ({ name, data_type, nullable: true, primary_key: false, auto_increment: false, default_value: null, ...extra });
const ORDERS_COLS = [info('id', 'bigint', { primary_key: true }), info('customer_id', 'bigint')];
const NOTE_COLS = [info('id', 'integer', { primary_key: true, auto_increment: true }), info('body', 'text')];

const TABLES = [
  metaFromSchema(table('public', 'customers', [col('id', 'integer')], ['id']), 'postgres'),
  metaFromSchema(ORDERS_SCHEMA, 'postgres'),
  metaFromSchema(table('sales', 'orders', [col('id', 'integer')], ['id']), 'postgres'),
  metaFromSchema(table('public', 'order_items', [col('order_id', 'bigint'), col('line', 'integer')], ['order_id', 'line'],
    [fk(['order_id'], 'orders', ['id'], 'public')]), 'postgres'),
  metaFromSchema(table(null, 'parents', [col('id', 'integer')], ['id']), 'sqlite'),
  metaFromSchema(table(null, 'sqlite_child', [col('parent_id', 'integer')], null, [fk(['parent_id'], 'parents', [])]), 'sqlite'),
];

test('identity and computed columns by engine spelling', () => {
  assert.equal(isGenerated('decimal(10,2) GENERATED ALWAYS AS (`id` * 2) STORED', 'mysql'), true);
  assert.equal(isGenerated('AS ([a]+[b]) PERSISTED', 'mssql'), true);
  assert.equal(isGenerated('timestamp', 'mssql'), true);
  assert.equal(isGenerated('timestamp', 'postgres'), false);
  assert.equal(isGenerated('rowversion', 'mssql'), true);
  assert.equal(isGenerated('timestamp GENERATED ALWAYS AS ROW START', 'mssql'), true);
  assert.equal(isGenerated('bigint GENERATED ALWAYS AS IDENTITY', 'postgres'), false);
  assert.equal(isIdentity('bigint GENERATED ALWAYS AS IDENTITY', false), true);
  assert.equal(isIdentity('int', true), true);
  assert.equal(isIdentity('int', false), false);
});

test('timestamp is a row version on SAP ASE, a date on SAP SQL Anywhere (both the sybase dialect)', () => {
  // SAP ASE (driver `sybase`): written by the server, out of the lists.
  assert.equal(isGenerated('timestamp', 'sybase', 'sybase'), true);
  const ase = metaFromColumns('dbo', 'pedidos', [info('alta', 'timestamp'), info('nombre', 'varchar(40)')], 'sybase', 'sybase');
  assert.deepEqual(ase.columns.map((c) => [c.name, c.generated]), [['alta', true], ['nombre', false]]);
  // SAP SQL Anywhere (driver `sqlanywhere`): a regular date column.
  assert.equal(isGenerated('timestamp', 'sybase', 'sqlanywhere'), false);
  const sa = metaFromColumns('DBA', 'pedidos', [info('alta', 'timestamp')], 'sybase', 'sqlanywhere');
  assert.equal(sa.columns[0].generated, false);
  const fromSchema = metaFromSchema(table('DBA', 'pedidos', [col('alta', 'timestamp')], null), 'sybase', 'sqlanywhere');
  assert.equal(fromSchema.columns[0].generated, false);
  // SQL Server's dialect needs no driver: every variant's timestamp is a row version.
  assert.equal(isGenerated('timestamp', 'mssql', 'azuresql'), true);
});

test('keys, identity and FKs come from database_schema; the columns store fills the rest', () => {
  const merged = mergeMeta(
    [metaFromSchema(ORDERS_SCHEMA, 'postgres')],
    [metaFromColumns('public', 'ORDERS', ORDERS_COLS, 'postgres'), metaFromColumns('public', 'notes', NOTE_COLS, 'postgres')],
  );
  assert.deepEqual(merged.map((t) => t.name), ['orders', 'notes']);
  assert.equal(merged[0].foreignKeys.length, 1);
  assert.deepEqual(merged[0].columns.find((c) => c.name === 'id'), { name: 'id', type: 'bigint', key: true, identity: true, generated: false });
  assert.deepEqual(merged[1].columns[0], { name: 'id', type: 'integer', key: true, identity: true, generated: false });
  assert.deepEqual(merged[1].foreignKeys, []);
});

test('tables are found as written, any case; a bare name only when unique', () => {
  const idx = metaIndex(TABLES);
  assert.equal(idx.table(['sales', 'orders'])?.schema, 'sales');
  assert.equal(idx.table(['CUSTOMERS'])?.name, 'customers');
  assert.equal(idx.table(['orders']), null); // public.orders and sales.orders
  assert.equal(idx.table(['db', 'Public', 'Order_Items'])?.name, 'order_items');
  assert.equal(idx.table(['nowhere']), null);
});

test('relations go both ways; a key without columns references the primary key', () => {
  const idx = metaIndex(TABLES);
  assert.deepEqual(
    idx.relations(['public', 'orders']).map((r) => [r.other.name, r.outgoing, r.columns, r.otherColumns]),
    [['customers', true, ['customer_id'], ['id']], ['order_items', false, ['id'], ['order_id']]],
  );
  assert.deepEqual(idx.relations(['sqlite_child'])[0].otherColumns, ['id']);
  assert.deepEqual(idx.relations(['parents']).map((r) => [r.other.name, r.outgoing, r.columns]), [['sqlite_child', false, ['id']]]);
  assert.deepEqual(idx.relations(['nowhere']), []);
});

test('database_schema is read only where it gives keys without a bill', () => {
  assert.equal(schemaWanted({ capabilities: { foreign_keys: true } }), true);
  assert.equal(schemaWanted({ capabilities: { foreign_keys: true, billed_metadata: true } }), false);
  assert.equal(schemaWanted({ capabilities: { foreign_keys: false } }), false);
  assert.equal(schemaWanted(undefined), false);
});
