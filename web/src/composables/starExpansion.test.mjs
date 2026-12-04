// Tests for `*` expansion (starExpansion.ts) and the statement sources it
// reads (sqlCompletion.sourcesAt). Run:
// `node --test src/composables/starExpansion.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { nameTree, sourcesAt } = await import('./sqlCompletion.ts');
const { expandStar, starAt, withStarActions } = await import('./starExpansion.ts');
const { maskSql } = await import('./sqlCompletion.ts');
const { writeIdent } = await import('./sqlIdent.ts');

const tree = nameTree({ customers: ['id', 'name'], orders: ['id', 'customer_id', 'total'], pending: [], 'Order Items': ['Line Id', 'qty'] });
const q = (l) => writeIdent(l, 'postgres');
/** `‸` marks the caret. */
function ex(text, names = tree) {
  const pos = text.indexOf('‸');
  return expandStar(text.slice(0, pos) + text.slice(pos + 1), pos, names, q);
}

test('one table: bare names in place of the star', () => {
  assert.deepEqual(ex('SELECT *‸ FROM customers'), { from: 7, to: 8, insert: 'id, name' });
  assert.deepEqual(ex('SELECT ‸* FROM customers'), { from: 7, to: 8, insert: 'id, name' });
});

test('several tables: qualified by alias; t.* only that table', () => {
  const j = ' FROM customers c JOIN orders o ON o.customer_id = c.id';
  assert.equal(ex(`SELECT *‸${j}`).insert, 'c.id, c.name, o.id, o.customer_id, o.total');
  assert.equal(ex(`SELECT o.*‸${j}`).insert, 'o.id, o.customer_id, o.total');
  assert.deepEqual(ex(`SELECT o.*‸${j}`).from, 7);
  assert.equal(ex('SELECT c.id, *‸ FROM customers c').insert, 'id, name');
  assert.equal(ex('SELECT DISTINCT TOP (5) *‸ FROM customers').insert, 'id, name');
});

test('stars that are not select items are left alone', () => {
  assert.equal(ex('SELECT count(*‸) FROM customers'), null);
  assert.equal(ex('SELECT id *‸ 2 FROM customers'), null);
  assert.equal(ex('SELECT 2 *‸ 3'), null);
  assert.equal(ex('SELECT f(a, *‸) FROM customers'), null);
  assert.equal(ex("SELECT '*‸' FROM customers"), null);
  assert.equal(ex('SELECT a /* *‸ */ FROM customers'), null);
});

test('the statement under the caret only; quoted names stay quoted', () => {
  assert.equal(ex('SELECT * FROM orders;\nSELECT *‸ FROM customers').insert, 'id, name');
  assert.equal(ex('SELECT *‸ FROM "Order Items"').insert, '"Line Id", qty');
  assert.equal(ex('SELECT * FROM (SELECT *‸ FROM orders) x').insert, 'id, customer_id, total');
});

test('columns not loaded are asked for', () => {
  assert.deepEqual(ex('SELECT *‸ FROM pending'), { needColumns: [['pending']] });
});

test('a star site is found from either side of the star', () => {
  const m = maskSql('SELECT o.* FROM orders o');
  assert.deepEqual(starAt(m, 10), { from: 7, to: 10, qualifier: 'o' });
  assert.deepEqual(starAt(m, 9), { from: 7, to: 10, qualifier: 'o' });
  assert.equal(starAt(m, 4), null);
});

test('the sources of the query under the caret', () => {
  const doc = 'SELECT * FROM sales.orders o JOIN customers ON 1 = 1';
  assert.deepEqual(sourcesAt(doc, 8, tree), [
    { name: 'o', aliased: true, path: ['sales', 'orders'], columns: [] },
    { name: 'customers', aliased: false, path: ['customers'], columns: ['id', 'name'] },
  ]);
});

test('the select-star warning gets the expansion as its action', () => {
  const d = [{ from: 7, to: 8, severity: 'warning', message: 'm', source: 'select-star' }, { from: 0, to: 6, severity: 'info', message: 'n', source: 'other' }];
  const out = withStarActions(d, (p) => (p === 7 ? { from: 7, to: 8, insert: 'id' } : null), 'Expandir columnas');
  assert.equal(out[0].actions[0].name, 'Expandir columnas');
  assert.equal(out[1].actions, undefined);
  assert.equal(withStarActions(d, () => null, 'x')[0].actions, undefined);
  // Applying it recomputes at the diagnostic's current position.
  const sent = [];
  out[0].actions[0].apply({ dispatch: (tr) => sent.push(tr) }, 7, 8);
  assert.deepEqual(sent, [{ changes: { from: 7, to: 8, insert: 'id' } }]);
});

test('names are written as the dialect reads them: reserved words and case quoted', () => {
  const pg = nameTree({ accounts: ['id', 'user'], Orders: ['Id', 'total'] });
  assert.equal(ex('SELECT *‸ FROM accounts', pg).insert, 'id, "user"');
  assert.equal(ex('SELECT *‸ FROM "Orders"', pg).insert, '"Id", total');
  assert.equal(ex('SELECT *‸ FROM "Orders" JOIN accounts a ON 1=1', pg).insert, '"Orders"."Id", "Orders".total, a.id, a."user"');
});

test('derived tables keep their place in FROM; one with an unnamed column stays t.*', () => {
  const t = nameTree({ customers: ['id', 'name'], orders: ['id', 'total'] });
  assert.equal(ex('SELECT *‸ FROM (SELECT id AS k FROM orders) d JOIN customers c ON 1=1', t).insert, 'd.k, c.id, c.name');
  assert.equal(
    ex('SELECT *‸ FROM orders o JOIN (SELECT id AS k FROM orders) d ON 1=1 JOIN customers c ON 1=1', t).insert,
    'o.id, o.total, d.k, c.id, c.name',
  );
  assert.equal(ex('WITH x AS (SELECT id AS k FROM orders) SELECT *‸ FROM customers c JOIN x ON 1=1', t).insert, 'c.id, c.name, x.k');
  // `total*2` has no name: its source keeps its star, nothing is lost.
  assert.equal(ex('SELECT *‸ FROM (SELECT id, total*2 FROM orders) d JOIN customers c ON 1=1', t).insert, 'd.*, c.id, c.name');
  assert.equal(ex('SELECT *‸ FROM (SELECT count(*) FROM orders) d', t), null);
  assert.equal(ex('SELECT d.*‸ FROM (SELECT id, total*2 FROM orders) d JOIN customers c ON 1=1', t), null);
});
