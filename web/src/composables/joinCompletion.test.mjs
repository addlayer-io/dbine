// Tests for JOIN … ON completion from foreign keys (joinCompletion.ts) and
// the related tables after JOIN (sqlCompletion.nameCompletion). Run:
// `node --test src/composables/joinCompletion.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';
import { EditorState } from '@codemirror/state';
import { CompletionContext } from '@codemirror/autocomplete';
import { StandardSQL } from '@codemirror/lang-sql';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { joinOnAt, onConditions, relatedTables } = await import('./joinCompletion.ts');
const { maskSql, nameCompletion, nameTree, sourcesAt } = await import('./sqlCompletion.ts');
const { metaFromSchema, metaIndex } = await import('./completionMeta.ts');
const { writeIdent } = await import('./sqlIdent.ts');
const { autoAlias } = await import('./autoAlias.ts');

const col = (name) => ({ name, data_type: 'int', nullable: true, default_value: null, auto_increment: false, comment: null, options: {} });
const fk = (columns, ref_table, ref_columns) => ({ name: null, columns, ref_schema: null, ref_table, ref_columns, on_delete: null, on_update: null });
const table = (name, columns, pk, fks = []) => metaFromSchema({
  kind: 'table', schema: null, name, columns: columns.map(col), primary_key: pk ? { name: null, columns: pk } : null,
  foreign_keys: fks, indexes: [], comment: null, options: {},
}, 'postgres');

const TABLES = [
  table('customers', ['id'], ['id']),
  table('orders', ['id', 'customer_id'], ['id'], [fk(['customer_id'], 'customers', ['id'])]),
  table('order_items', ['order_id', 'line', 'product_id'], ['order_id', 'line'], [fk(['order_id'], 'orders', ['id']), fk(['product_id'], 'products', ['id'])]),
  table('products', ['id'], ['id']),
  table('employees', ['id', 'manager_id'], ['id'], [fk(['manager_id'], 'employees', ['id'])]),
  table('shipments', ['order_id', 'order_line'], null, [fk(['order_id', 'order_line'], 'order_items', ['order_id', 'line'])]),
  table('parents', ['id'], ['id']),
  table('sqlite_child', ['parent_id'], null, [fk(['parent_id'], 'parents', [])]),
  table('Order Notes', ['order_id'], null, [fk(['order_id'], 'orders', ['id'])]),
];
const idx = metaIndex(TABLES);
const tree = nameTree(Object.fromEntries(TABLES.map((t) => [t.name, t.columns.map((c) => c.name)])));
const quote = (l) => writeIdent(l, 'postgres');
const on = (text) => onConditions(joinOnAt(maskSql(text)), sourcesAt(text, text.length, tree), idx, quote, () => 'fk');
const labels = (opts) => opts.map((o) => o.label);

/** `|` marks the cursor. */
function ctxOf(text, explicit = true) {
  const pos = text.indexOf('|');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  const state = EditorState.create({ doc, extensions: [StandardSQL.language] });
  return new CompletionContext(state, pos, explicit);
}

test('the JOIN … ON position and what it joins', () => {
  assert.deepEqual(joinOnAt('SELECT * FROM a JOIN sales.b AS x ON '), { table: ['sales', 'b'], alias: 'x' });
  assert.deepEqual(joinOnAt('SELECT * FROM a\nLEFT JOIN "B c"\n  ON '), { table: ['B c'], alias: null });
  assert.equal(joinOnAt('SELECT * FROM a JOIN b ON a.id = '), null);
  assert.equal(joinOnAt('SELECT * FROM a WHERE x ON '), null);
});

test('the full condition for each key, the new table first', () => {
  assert.deepEqual(labels(on('SELECT * FROM orders o JOIN customers c ON ')), ['c.id = o.customer_id']);
  assert.deepEqual(labels(on('SELECT * FROM orders JOIN customers ON ')), ['customers.id = orders.customer_id']);
  const first = on('SELECT * FROM orders o JOIN customers c ON ')[0];
  assert.equal(first.boost, 99);
  assert.equal(first.apply, first.label);
  assert.equal(first.detail, 'fk');
  assert.deepEqual(labels(on('SELECT * FROM orders o JOIN "Order Notes" ON ')), ['"Order Notes".order_id = o.id']);
});

test('self, composite and bare REFERENCES keys', () => {
  assert.deepEqual(labels(on('SELECT * FROM employees e JOIN employees e2 ON ')).sort(), ['e2.id = e.manager_id', 'e2.manager_id = e.id']);
  assert.deepEqual(labels(on('SELECT * FROM order_items oi JOIN shipments s ON ')), ['s.order_id = oi.order_id AND s.order_line = oi.line']);
  assert.deepEqual(labels(on('SELECT * FROM parents p JOIN sqlite_child k ON ')), ['k.parent_id = p.id']);
});

test('every table already in the query, each key once', () => {
  assert.deepEqual(labels(on('SELECT * FROM customers c JOIN products p ON 1 = 1 JOIN orders o ON ')), ['o.customer_id = c.id']);
  assert.deepEqual(labels(on('SELECT * FROM orders o, products p JOIN order_items i ON ')), ['i.order_id = o.id', 'i.product_id = p.id']);
});

test('after JOIN the related tables come first, once', () => {
  const r = nameCompletion(ctxOf('SELECT * FROM orders o JOIN |'), tree, quote, '', { joinTables: (s) => relatedTables(s, idx, (t) => `FK ${t}`) }).result;
  assert.deepEqual(r.options.filter((o) => o.boost === 10).map((o) => o.label).sort(), ['Order Notes', 'customers', 'order_items']);
  assert.equal(r.options.filter((o) => o.label === 'customers').length, 1);
  assert.equal(r.options.find((o) => o.label === 'customers').detail, 'FK orders');
  assert.equal(r.options.find((o) => o.label === 'Order Notes').apply, '"Order Notes"');
  // Not after FROM, and not while typing the joined table's alias.
  const f = nameCompletion(ctxOf('SELECT * FROM |'), tree, quote, '', { joinTables: (s) => relatedTables(s, idx, String) }).result;
  assert.equal(f.options.filter((o) => o.boost === 10).length, 0);
});

test('no keys, no conditions', () => {
  assert.deepEqual(on('SELECT * FROM products p JOIN customers c ON '), []);
  assert.deepEqual(on('SELECT * FROM nowhere n JOIN customers c ON '), []);
  assert.deepEqual(relatedTables([{ name: 'p', aliased: true, path: ['products'], columns: [] }], idx, String).map((t) => t.label), ['order_items']);
});

test('a related table keeps the schema the query writes', () => {
  const t = (schema, name, columns, fks = []) => metaFromSchema({
    kind: 'table', schema, name, columns: columns.map(col), primary_key: { name: null, columns: ['id'] },
    foreign_keys: fks, indexes: [], comment: null, options: {},
  }, 'postgres');
  const fks = (column, ref_schema, ref_table) => [{ name: null, columns: [column], ref_schema, ref_table, ref_columns: ['id'], on_delete: null, on_update: null }];
  const meta = metaIndex([
    t('sales', 'customers', ['id']), t('sales', 'orders', ['id', 'customer_id'], fks('customer_id', 'sales', 'customers')),
    t('public', 'orders', ['id']),
    t('public', 'clients', ['id']), t('public', 'invoices', ['id', 'client_id'], fks('client_id', 'public', 'clients')),
    t('audit', 'visits', ['id', 'client_id'], fks('client_id', 'public', 'clients')),
  ]);
  const names = nameTree({
    'sales.customers': ['id'], 'sales.orders': ['id', 'customer_id'], 'public.orders': ['id'],
    'public.clients': ['id'], 'public.invoices': ['id', 'client_id'], 'audit.visits': ['id', 'client_id'],
  });
  const slot = { alias: autoAlias(() => true), joinTables: (s) => relatedTables(s, meta, String) };
  const picked = (text) => {
    const r = nameCompletion(ctxOf(text), names, quote, 'postgres', slot).result;
    return r.options.filter((o) => o.boost === 10).map((o) => [o.label, o.apply]);
  };
  // Written with its schema: the related table goes with its own.
  assert.deepEqual(picked('SELECT * FROM sales.customers c JOIN |'), [['orders', 'sales.orders o']]);
  // Written bare: a table in the same schema goes bare, one in another
  // schema with it.
  assert.deepEqual(picked('SELECT * FROM clients c JOIN |').sort(), [['invoices', 'invoices i'], ['visits', 'audit.visits v']]);
  // And the ON condition follows the qualified join.
  const sql = 'SELECT * FROM sales.customers c JOIN sales.orders o ON ';
  const cond = onConditions(joinOnAt(maskSql(sql)), sourcesAt(sql, sql.length, names), meta, quote, () => '');
  assert.deepEqual(labels(cond), ['o.customer_id = c.id']);
});

test('conditions write names as the dialect reads them', () => {
  const t = (name, columns, fks = []) => metaFromSchema({
    kind: 'table', schema: null, name, columns: columns.map(col), primary_key: null,
    foreign_keys: fks, indexes: [], comment: null, options: {},
  }, 'postgres');
  const meta = metaIndex([
    t('accounts', ['id', 'user']),
    t('Orders', ['Id', 'user'], [{ name: null, columns: ['user'], ref_schema: null, ref_table: 'accounts', ref_columns: ['user'], on_delete: null, on_update: null }]),
  ]);
  const names = nameTree({ accounts: ['id', 'user'], Orders: ['Id', 'user'] });
  const sql = 'SELECT * FROM accounts a JOIN "Orders" ON ';
  const cond = onConditions(joinOnAt(maskSql(sql)), sourcesAt(sql, sql.length, names), meta, quote, () => '');
  assert.deepEqual(labels(cond), ['"Orders"."user" = a."user"']);
});
