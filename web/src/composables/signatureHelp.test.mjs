// Tests for signature help (signatureHelp.ts): the catalog's argument text
// read as parameters, the call under the caret and the tooltip's text. Run:
// `node --test src/composables/signatureHelp.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { callAt, entriesFor, paramsOf, parseArgs, signatureView } = await import('./signatureHelp.ts');
const { maskSql } = await import('./sqlCompletion.ts');

/** `‸` marks the caret: the call's path and argument, or null. */
function site(text, dialect = '') {
  const pos = text.indexOf('‸');
  const s = callAt(maskSql(text.slice(0, pos) + text.slice(pos + 1), dialect), pos);
  return s ? { path: s.path, arg: s.arg } : null;
}

test('args become parameters only in name-type form', () => {
  assert.deepEqual(parseArgs("(a integer, b text DEFAULT 'x')"), [
    { name: 'a', type: 'integer', mode: 'in', optional: false },
    { name: 'b', type: 'text', mode: 'in', optional: true },
  ]);
  assert.deepEqual(parseArgs('(@neto decimal(18,2), @pais nchar(2))').map((p) => p.type), ['decimal(18,2)', 'nchar(2)']);
  assert.deepEqual(
    parseArgs('(IN p_id int, OUT p_total decimal(10,2), @c int = 1 OUTPUT)').map((p) => [p.mode, p.optional]),
    [['in', false], ['out', false], ['in_out', true]],
  );
  assert.deepEqual(parseArgs('()'), []);
  assert.deepEqual(parseArgs('(VARIADIC nums integer[], s STRUCT<a INT64, b STRING>)').map((p) => [p.name, p.type, p.mode]), [
    ['nums', 'integer[]', 'variadic'], ['s', 'STRUCT<a INT64, b STRING>', 'in'],
  ]);
  assert.deepEqual(parseArgs('(A IN NUMBER, B IN OUT VARCHAR2)').map((p) => [p.name, p.type, p.mode]), [['A', 'NUMBER', 'in'], ['B', 'VARCHAR2', 'in_out']]);
  for (const a of ['(x)', '(x, accuracy)', '(...)', '(*)', '(start_timestamp TIMESTAMP[, read_options ARRAY<STRING>])', '', 'x int']) {
    assert.equal(parseArgs(a), null, a);
  }
});

test('the argument index skips nested calls, strings and comments', () => {
  assert.deepEqual(site("SELECT round(f(a, b), 'x,y'‸"), { path: ['round'], arg: 1 });
  assert.deepEqual(site('SELECT round(1, /* , */ 2‸'), { path: ['round'], arg: 1 });
  assert.deepEqual(site('SELECT f(g(1‸'), { path: ['g'], arg: 0 });
  assert.deepEqual(site('SELECT sales.total(1, ‸'), { path: ['sales', 'total'], arg: 1 });
  assert.deepEqual(site('SELECT round((1 + 2), (3 + ‸'), { path: ['round'], arg: 1 });
  assert.deepEqual(site('SELECT f(1);\nSELECT g(‸'), { path: ['g'], arg: 0 });
  assert.equal(site('SELECT f(1) ‸'), null);
});

test('named T-SQL arguments pick their parameter', () => {
  const s = callAt(maskSql('EXEC dbo.p @b = 1, @a = ', 'mssql'), 24);
  assert.deepEqual([s.style, s.path, s.arg, s.named], ['exec', ['dbo', 'p'], 1, 'a']);
  const v = signatureView('dbo.p', [{ params: parseArgs('(@a int, @b int)'), args: '', returns: '' }], s, (n) => `+${n}`);
  assert.equal(v.text.slice(...v.active), '@a int');
  // Over several lines, after a return value, and not once the next statement starts.
  assert.deepEqual(site('EXEC @rc = dbo.p\n  @a = 1,\n  ‸', 'mssql'), { path: ['dbo', 'p'], arg: 1 });
  assert.deepEqual(site('SELECT 1\nEXECUTE p 1, ‸', 'mssql'), { path: ['p'], arg: 1 });
  assert.equal(site('EXEC p @a = 1\nSELECT ‸', 'mssql'), null);
  assert.equal(site('EXEC p‸', 'mssql'), null);
});

test('no signature in lists that are not calls', () => {
  for (const t of ['INSERT INTO round (a, ‸', 'WHERE x IN (1, ‸', 'VALUES (1, ‸', 'CREATE FUNCTION f(a int, ‸', 'SELECT * FROM (SELECT ‸', 'WHERE id IN (SELECT a FROM t WHERE f(1) = ‸']) {
    assert.equal(site(t), null, t);
  }
});

test('the signature text, the current parameter and the other overloads', () => {
  const c = [
    { params: parseArgs('(x numeric)'), args: '(x numeric)', returns: 'numeric' },
    { params: parseArgs('(x numeric, s int)'), args: '(x numeric, s int)', returns: 'numeric' },
  ];
  const v = signatureView('round', c, { arg: 1, named: null }, (n) => `+${n}`);
  assert.equal(v.text, 'round(x numeric, s int) → numeric  +1');
  assert.equal(v.text.slice(...v.active), 's int');
  const r = signatureView('total', [{
    params: paramsOf({ params: [{ name: 'p_cliente', data_type: 'bigint', mode: 'in', has_default: false }, { name: 'p_desde', data_type: 'date', mode: 'in', has_default: true }], returns: 'numeric' }),
    args: '', returns: 'numeric',
  }], { arg: 0, named: null }, String);
  assert.equal(r.text, 'total(p_cliente bigint, [p_desde date]) → numeric');
  assert.equal(r.text.slice(...r.active), 'p_cliente bigint');
  assert.equal(signatureView('len', [{ params: null, args: '(x)', returns: '' }], { arg: 0, named: null }, String).active, null);
  assert.equal(signatureView('len', [{ params: null, args: '(x)', returns: '' }], { arg: 0, named: null }, String).text, 'len(x)');
  const out = signatureView('p', [{ params: parseArgs('(IN a int, OUT b int)'), args: '', returns: '' }], { arg: 1, named: null }, String);
  assert.equal(out.text, 'p(a int, OUT b int)');
  assert.equal(out.text.slice(...out.active), 'OUT b int');
  const variadic = signatureView('concat_ws', [{ params: parseArgs('(sep text, VARIADIC xs text[])'), args: '', returns: 'text' }], { arg: 4, named: null }, String);
  assert.equal(variadic.text.slice(...variadic.active), 'VARIADIC xs text[]');
});

test("a call's catalog entries, by name and by schema", () => {
  const F = (name, schema = '') => ({ name, kind: 'scalar', args: '', returns: '', description: '', schema });
  const list = [F('round'), F('ROUND'), F('total', 'sales'), F('total', 'other')];
  assert.equal(entriesFor(list, ['Round']).length, 2);
  assert.equal(entriesFor(list, ['total']).length, 2);
  assert.deepEqual(entriesFor(list, ['SALES', 'total']).map((f) => f.schema), ['sales']);
  assert.deepEqual(entriesFor(list, ['db', 'sales', 'total']).map((f) => f.schema), ['sales']);
  assert.deepEqual(entriesFor(list, ['nope']), []);
});
