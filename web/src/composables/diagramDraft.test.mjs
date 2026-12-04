// Tests for the ER diagram's edit draft. Run: `node --test
// src/composables/diagramDraft.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// diagramDraft.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files.
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const {
  addRelation, addTable, afterRun, applyEdit, canEditDiagram, currentTables, dependents, diagramSnapshot, draftChanges, dropColumn, dropRelation, dropTable, editMarks, entryOf,
  lostData, nameTaken, proposeFkName, relationIssues, relationText, startDraft, checksOn, notRun, nameLimit, fitName,
} = await import('./diagramDraft.ts');
const { keyOf } = await import('./diagramLayout.ts');

const col = (name, data_type = 'int', nullable = true) => ({ name, data_type, nullable, default_value: null, auto_increment: false, comment: null, options: {} });
const tbl = (name, columns, extra = {}) => ({ kind: 'table', schema: 'public', name, columns, primary_key: null, foreign_keys: [], indexes: [], comment: null, options: {}, ...extra });
const ref = (name) => ({ schema: 'public', name });
const customers = tbl('customers', [col('id', 'int', false), col('email', 'varchar(200)')], {
  primary_key: { name: 'customers_pkey', columns: ['id'] },
  indexes: [{ name: 'customers_email_key', columns: ['email'], unique: true, kind: null, filter: null }],
});
const orders = tbl('orders', [col('id', 'int', false), col('customer_id'), col('note', 'text')], {
  primary_key: { name: 'orders_pkey', columns: ['id'] },
  foreign_keys: [{ name: 'orders_customer_id_fkey', columns: ['customer_id'], ref_schema: 'public', ref_table: 'customers', ref_columns: ['id'], on_delete: null, on_update: null }],
  indexes: [{ name: 'orders_note_idx', columns: ['note'], unique: false, kind: null, filter: null }],
});
const audit = tbl('audit', [col('id', 'int', false), col('customer_email', 'varchar(200)')], {
  foreign_keys: [{ name: 'audit_email_fk', columns: ['customer_email'], ref_schema: 'public', ref_table: 'customers', ref_columns: ['email'], on_delete: null, on_update: null }],
});
const named = (ch) => ch.map((c) => [c.op, (c.table ?? c.new).name]);

test('a fresh draft has no changes, and an edit that changes nothing stays none', () => {
  const d = startDraft([customers, orders]);
  assert.deepEqual(draftChanges(d), []);
  const id = entryOf(d, ref('orders')).id;
  assert.deepEqual(draftChanges(applyEdit(d, id, Object.fromEntries(Object.entries(orders).reverse()), null).draft), [], 'key order is no change');
  const normalized = { ...orders, options: { engine: 'x' } }; // what the designer's normalization adds
  const e = applyEdit(d, id, normalized, normalized).draft;
  assert.deepEqual(draftChanges(e), [], "the designer's baseline is the ALTER's start");
  const f = dropRelation(e, id, 0);
  const [alter] = draftChanges(f);
  assert.deepEqual([alter.op, alter.old.options, alter.new.foreign_keys], ['alter', { engine: 'x' }, []]);
  const back = addRelation(f, { from: { ...ref('orders'), column: 'customer_id' }, to: { ...ref('customers'), column: 'id' }, name: 'orders_customer_id_fkey', on_delete: null, on_update: null });
  assert.deepEqual(draftChanges(back), [], 'putting it back undoes the change');
  assert.equal(orders.foreign_keys.length, 1, 'inputs are never mutated');
});

test('changes come as drops, creates and alters', () => {
  let d = startDraft([customers, orders, audit]);
  d = addTable(d, tbl('payments', [col('id', 'int', false)]));
  d = addTable(d, tbl('tmp', [col('id')]));
  d = dropTable(d, entryOf(d, ref('tmp')).id);
  d = dropTable(d, entryOf(d, ref('audit')).id);
  d = dropColumn(d, entryOf(d, ref('orders')).id, 'note');
  const ch = draftChanges(d);
  assert.deepEqual(named(ch), [['drop', 'audit'], ['create', 'payments'], ['alter', 'orders']]);
  assert.deepEqual(ch[0].table, audit, 'a drop names the table as the database has it');
  assert.deepEqual([ch[2].old, ch[2].new.columns.map((c) => c.name), ch[2].new.indexes], [orders, ['id', 'customer_id'], []]);
  assert.deepEqual(currentTables(d).map((t) => t.name), ['customers', 'orders', 'payments']);
});

test('dropping a column takes its relations everywhere, also from tables the diagram hides', () => {
  const d = startDraft([customers, orders, audit]);
  const id = entryOf(d, ref('customers')).id;
  assert.deepEqual(dependents(d, ref('customers'), 'email').map((x) => [x.table.name, x.fk.name]), [['audit', 'audit_email_fk']]);
  const ch = draftChanges(dropColumn(d, id, 'email'));
  assert.deepEqual(named(ch), [['alter', 'audit'], ['alter', 'customers']]);
  assert.deepEqual([ch[0].new.foreign_keys, ch[1].new.indexes], [[], []]);
  const e = dropColumn(d, id, 'id');
  assert.equal(currentTables(e).find((t) => t.name === 'customers').primary_key, null);
  assert.deepEqual(currentTables(e).find((t) => t.name === 'orders').foreign_keys, []);
});

test('dropping a table takes the relations that point to it', () => {
  const d = startDraft([customers, orders, audit]);
  assert.deepEqual(dependents(d, ref('customers')).map((x) => x.table.name), ['audit', 'orders']);
  assert.deepEqual(named(draftChanges(dropTable(d, entryOf(d, ref('customers')).id))), [['drop', 'customers'], ['alter', 'audit'], ['alter', 'orders']]);
  assert.equal(relationText(ref('orders'), orders.foreign_keys[0]), 'public.orders(customer_id) → public.customers(id)');
});

test("a relation goes from the dragged column to the target column, and follows a new table's rename", () => {
  let d = startDraft([customers, orders]);
  d = addTable(d, tbl('pay', [col('id', 'int', false), col('order_id')], { primary_key: { name: null, columns: ['id'] } }));
  d = addRelation(d, { from: { ...ref('pay'), column: 'order_id' }, to: { ...ref('orders'), column: 'id' }, name: 'fk_pay_orders', on_delete: 'CASCADE', on_update: null });
  d = addRelation(d, { from: { ...ref('orders'), column: 'customer_id' }, to: { ...ref('pay'), column: 'id' }, name: 'fk_o_pay', on_delete: null, on_update: null });
  assert.deepEqual(currentTables(d).find((t) => t.name === 'pay').foreign_keys,
    [{ name: 'fk_pay_orders', columns: ['order_id'], ref_schema: 'public', ref_table: 'orders', ref_columns: ['id'], on_delete: 'CASCADE', on_update: null }]);
  const payId = entryOf(d, ref('pay')).id;
  const renamed = { ...currentTables(d).find((t) => t.name === 'pay'), name: 'payments' };
  const r = applyEdit(d, payId, renamed, null);
  assert.deepEqual([currentTables(r.draft).find((t) => t.name === 'orders').foreign_keys[1].ref_table, r.dropped], ['payments', []]);
  const s = applyEdit(r.draft, payId, { ...renamed, columns: renamed.columns.filter((c) => c.name !== 'id'), primary_key: null }, null);
  assert.deepEqual(s.dropped.map((x) => [x.table.name, x.fk.name]), [['orders', 'fk_o_pay']]);
  assert.deepEqual(named(draftChanges(s.draft)), [['create', 'payments']], 'orders is back as it was');
});

test('a relation is checked before it is drawn', () => {
  const d = startDraft([customers, orders, audit]);
  const c = (name, column) => ({ ...ref(name), column });
  assert.deepEqual(relationIssues(d, c('orders', 'customer_id'), c('orders', 'customer_id')), ['sameColumn']);
  assert.deepEqual(relationIssues(d, c('orders', 'customer_id'), c('customers', 'id')), ['exists']);
  assert.deepEqual(relationIssues(d, c('orders', 'note'), c('customers', 'id')), ['typeMismatch']);
  assert.deepEqual(relationIssues(d, c('orders', 'customer_id'), c('audit', 'customer_email')), ['typeMismatch', 'targetNotUnique']);
  assert.deepEqual(relationIssues(d, c('orders', 'id'), c('customers', 'id')), []);
  assert.deepEqual(relationIssues(startDraft([customers, tbl('t', [col('e', 'VARCHAR (200)')])]), c('t', 'e'), c('customers', 'email')), []);
});

test('a table name is taken by any table now in the draft', () => {
  let d = startDraft([customers, orders, audit]);
  assert.equal(nameTaken(d, { schema: 'public', name: 'ORDERS' }, null), true);
  assert.equal(nameTaken(d, { schema: 'ventas', name: 'orders' }, null), false);
  assert.equal(nameTaken(d, ref('orders'), entryOf(d, ref('orders')).id), false, 'itself');
  d = dropTable(d, entryOf(d, ref('audit')).id);
  assert.equal(nameTaken(d, ref('audit'), null), false, 'a dropped table frees its name');
});

test("a relation's name follows the engine", () => {
  const from = { ...ref('orders'), column: 'customer_id' };
  const to = ref('customers');
  const d = startDraft([customers, orders]);
  assert.equal(proposeFkName(d, from, to, 'postgres', 'lower'), 'orders_customer_id_fkey_2');
  assert.equal(proposeFkName(startDraft([customers, tbl('orders', orders.columns)]), from, to, 'postgres', 'lower'), 'orders_customer_id_fkey');
  assert.equal(proposeFkName(d, from, to, 'mysql', 'none'), 'orders_ibfk_1');
  const taken = startDraft([customers, { ...orders, foreign_keys: [{ ...orders.foreign_keys[0], name: 'orders_ibfk_1' }] }]);
  assert.equal(proposeFkName(taken, from, to, 'mysql', 'none'), 'orders_ibfk_2');
  assert.equal(proposeFkName(d, from, to, 'mssql', 'none'), 'FK_orders_customers');
  assert.equal(proposeFkName(d, from, to, 'oracle', 'upper'), 'FK_ORDERS_CUSTOMERS');
  assert.equal(proposeFkName(d, from, to, 'sqlite', 'none'), 'fk_orders_customers');
  const long = 'x'.repeat(70);
  const dl = startDraft([customers, tbl(long, [col('customer_id')])]);
  assert.equal(proposeFkName(dl, { ...from, name: long }, to, 'postgres', 'lower').length, 63);
  assert.equal(proposeFkName(dl, { ...from, name: long }, to, 'oracle', 'upper').length, 30);
});

test('cards say what is new or changed', () => {
  let d = startDraft([customers, orders]);
  d = addTable(d, tbl('pay', [col('id')]));
  d = dropColumn(d, entryOf(d, ref('orders')).id, 'note');
  assert.deepEqual(editMarks(d), { [keyOf('public', 'orders')]: 'changed', [keyOf('public', 'pay')]: 'new' });
});

test('editing needs a designer that syncs its kind and a writable connection', () => {
  const conn = (read_only) => ({ config: { read_only } });
  const drv = (o) => ({ designer: { kind: 'table' }, supports_schema_sync: true, schema_sync_kinds: null, ...o });
  assert.equal(canEditDiagram(drv({}), conn(false)), 'ok');
  assert.equal(canEditDiagram(drv({}), conn(true)), 'readOnly');
  assert.equal(canEditDiagram(drv({ designer: null }), conn(false)), 'unsupported');
  assert.equal(canEditDiagram(drv({ supports_schema_sync: false }), conn(false)), 'unsupported');
  assert.equal(canEditDiagram(drv({ designer: { kind: 'key' }, supports_schema_sync: false, schema_sync_kinds: ['index'] }), conn(false)), 'unsupported');
  assert.equal(canEditDiagram(drv({ designer: { kind: 'index' }, supports_schema_sync: false, schema_sync_kinds: ['index'] }), conn(false)), 'ok');
  assert.equal(canEditDiagram(undefined, conn(false)), 'unsupported');
});

test('after a run the draft stays only when nothing changed', () => {
  assert.equal(afterRun({ done: 3, failed: null }), 'reload');
  assert.equal(afterRun({ done: 1, failed: [1, 'x'], rolled_back: false }), 'reload');
  assert.equal(afterRun({ done: 1, failed: [1, 'x'], rolled_back: true }), 'keep');
  assert.equal(afterRun({ done: 0, failed: [0, 'x'] }), 'keep');
});

test('a run names the tables and columns it drops with their data', () => {
  let d = startDraft([customers, orders, audit]);
  d = addTable(d, tbl('pay', [col('id')]));
  d = dropTable(d, entryOf(d, ref('audit')).id);
  d = dropColumn(d, entryOf(d, ref('orders')).id, 'note');
  d = dropRelation(d, entryOf(d, ref('orders')).id, 0);
  assert.deepEqual(lostData(draftChanges(d)), ['public.audit', 'public.orders.note']);
  assert.deepEqual(lostData(draftChanges(addTable(startDraft([orders]), tbl('x', [col('id')])))), []);
});

test("a diagram's snapshot holds its tables as they will be, scoped to them", () => {
  let d = startDraft([customers, orders, audit]);
  d = addTable(d, tbl('pay', [col('id')]));
  d = dropTable(d, entryOf(d, ref('audit')).id);
  const s = diagramSnapshot(currentTables(d), [ref('customers'), ref('pay'), ref('audit'), ref('gone')], 'postgres');
  assert.deepEqual([s.model.driver, s.model.tables.map((t) => t.name), s.model.objects], ['postgres', ['customers', 'pay'], []]);
  assert.deepEqual(s.scope, { schemas: 'all', kinds: ['table'],
    objects: [{ schema: 'public', kind: 'table', name: 'customers' }, { schema: 'public', kind: 'table', name: 'pay' }] });
  const all = diagramSnapshot(currentTables(d), null, 'postgres');
  assert.deepEqual([all.model.tables.map((t) => t.name), all.scope], [['customers', 'orders', 'pay'], { schemas: 'all', kinds: ['table'], objects: 'all' }]);
  assert.deepEqual(diagramSnapshot([{ ...customers, kind: 'collection', schema: null }], null, 'mongodb').scope.kinds, ['collection']);
});

test('tables that come wrapped in proxies (a reactive list) are edited without cloning errors', () => {
  const wrap = (o) => new Proxy(o, {});
  let d = startDraft([wrap(customers), wrap(orders)]);
  d = addRelation(d, { from: { ...ref('orders'), column: 'id' }, to: { ...ref('customers'), column: 'id' }, name: 'fk_x', on_delete: 'CASCADE', on_update: null });
  d = dropColumn(d, entryOf(d, ref('orders')).id, 'note');
  d = dropRelation(d, entryOf(d, ref('orders')).id, 0);
  d = dropTable(d, entryOf(d, ref('customers')).id);
  assert.deepEqual(named(draftChanges(d)), [['drop', 'customers'], ['alter', 'orders']]);
  assert.equal(diagramSnapshot(currentTables(d), null, 'postgres').model.tables.length, 1);
});

test('dropping a column takes the CHECK constraints that name it, and says so', () => {
  const prices = tbl('prices', [col('id', 'int', false), col('price', 'numeric'), col('price_min', 'numeric')], {
    checks: [{ name: 'ck_price', expression: '"price" > 0' }, { name: 'ck_min', expression: 'price_min >= 0' }, { name: null, expression: '([price] < 1000)' }],
  });
  const d = startDraft([prices]);
  assert.deepEqual(checksOn(d, ref('prices'), 'price').map((c) => c.expression), ['"price" > 0', '([price] < 1000)'], 'a word, quoted or not; never part of another name');
  const [alter] = draftChanges(dropColumn(d, entryOf(d, ref('prices')).id, 'price'));
  assert.deepEqual(alter.new.checks, [{ name: 'ck_min', expression: 'price_min >= 0' }]);
});

test("a new table's relation to itself follows its rename", () => {
  let d = startDraft([customers]);
  d = addTable(d, tbl('cat', [col('id', 'int', false), col('parent_id')], { primary_key: { name: null, columns: ['id'] } }));
  d = addRelation(d, { from: { ...ref('cat'), column: 'parent_id' }, to: { ...ref('cat'), column: 'id' }, name: 'fk_cat_cat', on_delete: null, on_update: null });
  const id = entryOf(d, ref('cat')).id;
  const r = applyEdit(d, id, { ...currentTables(d).find((t) => t.name === 'cat'), name: 'category' }, null);
  assert.deepEqual(currentTables(r.draft).find((t) => t.name === 'category').foreign_keys.map((f) => f.ref_table), ['category']);
});

test('new tables are created after the new tables they point to', () => {
  let d = startDraft([customers]);
  d = addTable(d, tbl('a_child', [col('id', 'int', false), col('z_id')], { foreign_keys: [{ name: 'fk', columns: ['z_id'], ref_schema: 'public', ref_table: 'z_parent', ref_columns: ['id'], on_delete: null, on_update: null }] }));
  d = addTable(d, tbl('z_parent', [col('id', 'int', false)]));
  d = addTable(d, tbl('m_alone', [col('id', 'int', false)]));
  assert.deepEqual(named(draftChanges(d)), [['create', 'm_alone'], ['create', 'z_parent'], ['create', 'a_child']]);
});

test('relation names fit the engine: case folded first, cut by bytes on whole characters', () => {
  assert.equal(fitName('ñandú_ñandú', 7, 'bytes'), 'ñandú', 'UTF-8 bytes, never half a character');
  assert.equal(fitName('a😀b', 3, 'bytes'), 'a', 'never half of a surrogate pair');
  assert.equal(fitName('a😀b', 2, 'chars'), 'a😀', 'characters, not UTF-16 units');
  const d = startDraft([customers, tbl('pedidos_ñ', [col('cliente_id')])]);
  const from = { ...ref('pedidos_ñ'), column: 'cliente_id' };
  const long = tbl('ñ'.repeat(40), [col('cliente_id')]);
  const name = proposeFkName(startDraft([customers, long]), { ...from, name: long.name }, ref('customers'), 'postgres', 'lower');
  assert.ok(new TextEncoder().encode(name).length <= 63, name);
  assert.equal(proposeFkName(d, from, ref('customers'), 'oracle', 'upper'), 'FK_PEDIDOS_Ñ_CUSTOMERS');
  assert.deepEqual([nameLimit('postgres', ''), nameLimit('oracle', 'Oracle Database 11g Release 11.2.0.4.0'), nameLimit('oracle', 'Oracle Database 19c Release 19.0.0.0.0'), nameLimit('mysql', '')],
    [{ max: 63, unit: 'bytes' }, { max: 30, unit: 'bytes' }, { max: 128, unit: 'bytes' }, { max: 64, unit: 'chars' }]);
});

test('after a partial run, the statements that did not run are listed', () => {
  assert.deepEqual(notRun(['A', 'B', 'C'], { done: 1, failed: [1, 'x'], rolled_back: false }), ['B', 'C']);
  assert.deepEqual(notRun(['A', 'B'], { done: 2, failed: null }), []);
  assert.deepEqual(notRun(['A', 'B'], { done: 0, failed: [0, 'x'], rolled_back: true }), ['A', 'B'], 'rolled back: none of them ran');
});

test('a draft of 2,000 tables stays quick to edit', () => {
  const many = Array.from({ length: 2000 }, (_, i) => tbl(`t${i}`, [col('id', 'int', false), col('p')], {
    primary_key: { name: null, columns: ['id'] },
    foreign_keys: i ? [{ name: `fk${i}`, columns: ['p'], ref_schema: 'public', ref_table: `t${i - 1}`, ref_columns: ['id'], on_delete: null, on_update: null }] : [],
  }));
  const d = startDraft(many);
  const t0 = performance.now();
  for (let i = 0; i < 5; i++) {
    dependents(d, ref(`t${i * 100}`));
    draftChanges(d);
  }
  const ms = (performance.now() - t0) / 5;
  assert.ok(ms < 25, `${ms.toFixed(1)} ms per edit`);
});
