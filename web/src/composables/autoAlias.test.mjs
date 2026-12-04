// Tests for the automatic table aliases (autoAlias.ts) and how name
// completion applies them (sqlCompletion.nameCompletion). Run:
// `node --test src/composables/autoAlias.test.mjs` from web/.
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
const { aliasFits, aliasFor, aliasSlot, autoAlias } = await import('./autoAlias.ts');
const { nameCompletion, nameTree } = await import('./sqlCompletion.ts');

/** `|` marks the cursor. */
function ctxOf(text, explicit = true) {
  const pos = text.indexOf('|');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  const state = EditorState.create({ doc, extensions: [StandardSQL.language] });
  return new CompletionContext(state, pos, explicit);
}
const quote = (l) => `"${l}"`;
const tree = nameTree({ orders: ['id'], order_items: ['order_id'], customers: ['id'], 'Order Lines': ['x'], 'sales.orders': ['id'] });
const optionFor = (answer, label) => answer.result.options.find((o) => o.label === label);

test('initials, unique in the statement, never a keyword', () => {
  assert.equal(aliasFor('order_items', new Set()), 'oi');
  assert.equal(aliasFor('sales.OrderItems', new Set()), 'oi');
  assert.equal(aliasFor('customers', new Set(['C'])), 'c2');
  assert.equal(aliasFor('customers', new Set(['c', 'c2'])), 'c3');
  assert.equal(aliasFor('in_stock', new Set()), 'is2');
  assert.equal(aliasFor('2024_sales', new Set()), 't2s');
  assert.equal(aliasFor('Order Lines', new Set()), 'ol');
  assert.equal(aliasFor('XMLData', new Set()), 'xd');
});

test('an alias is never a reserved word of any dialect', () => {
  // `add`, `user`, `from`, `key`: initials that spell a reserved word.
  assert.equal(aliasFor('address_data_details', new Set()), 'add2');
  assert.equal(aliasFor('ultra_select_extended_reports', new Set()), 'user2');
  assert.equal(aliasFor('fact_revenue_order_metrics', new Set()), 'from2');
  assert.equal(aliasFor('kpi_event_yields', new Set()), 'key2');
  // Oracle's `level`, SQL Server's `file`.
  assert.equal(aliasFor('line_entry_vendor_extra_list', new Set()), 'level2');
  assert.equal(aliasFor('fiscal_invoice_ledger_entries', new Set()), 'file2');
});

test('only where FROM or JOIN takes a table, and only with nothing named after it', () => {
  assert.equal(aliasSlot('SELECT * FROM '), true);
  assert.equal(aliasSlot('FROM a x\nLEFT JOIN '), true);
  assert.equal(aliasSlot('FROM a x, '), true);
  assert.equal(aliasSlot('INSERT INTO '), false);
  assert.equal(aliasSlot('UPDATE '), false);
  assert.equal(aliasSlot('DELETE FROM '), false);
  assert.equal(aliasSlot('DELETE TOP (5) FROM '), false);
  assert.equal(aliasSlot('delete top (10) percent from '), false);
  assert.equal(aliasSlot('SELECT a, '), false);
  assert.equal(aliasFits(''), true);
  assert.equal(aliasFits(' WHERE x = 1'), true);
  assert.equal(aliasFits(')'), true);
  assert.equal(aliasFits(' left join b'), true);
  assert.equal(aliasFits(' o ON o.id = 1'), false);
  assert.equal(aliasFits(' wherever'), false);
});

test('a picked table gets its alias; a second one gets its own', () => {
  const slot = { alias: autoAlias(() => true) };
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM ord|'), tree, quote, '', slot), 'orders').apply, 'orders o');
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM o|'), tree, quote, '', slot), 'orders').apply, 'orders o');
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM orders o JOIN ord|'), tree, quote, '', slot), 'order_items').apply, 'order_items oi');
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM customers c JOIN cus|'), tree, quote, '', slot), 'customers').apply, 'customers c2');
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM Ord|'), tree, quote, '', slot), 'Order Lines').apply, '"Order Lines" ol');
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM sales.|'), tree, quote, '', slot), 'orders').apply, 'orders o');
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM ord| x'), tree, quote, '', slot), 'orders').apply, undefined);
  assert.equal(optionFor(nameCompletion(ctxOf('INSERT INTO ord|'), tree, quote, '', slot), 'orders').apply, undefined);
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT * FROM ord|'), tree, quote, '', { alias: autoAlias(() => false) }), 'orders').apply, undefined);
  // Not after a dot that names a table's columns.
  assert.equal(optionFor(nameCompletion(ctxOf('SELECT orders.| FROM orders'), tree, quote, '', slot), 'id').apply, undefined);
});
