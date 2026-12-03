// The plan's reading: own time and cost, misestimates, "Mirá esto primero",
// the operator totals, the flame graph and "Ocultar valores".
// Run: `node --test src/composables/planInsights.test.mjs` from web/.
// Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  basisOf, findings, flame, flatten, inclusiveMs, layoutTree, maskExpr, maskPlan, maskRaw, maskSql,
  misestimateOf, misestimates, nodeAt, nodeWarnings, operatorRows, selfMs, ancestors,
} from './planInsights.ts';

const n = (op, f = {}, children = []) => ({
  op, detail: '', object: null, total_cost: null, self_cost: null, est_rows: null, actual_rows: null,
  executions: null, actual_ms: null, warnings: [], props: [], children, ...f,
});
const plan = (root, actual = true) => ({ statement: 'select 1', root, actual, raw_format: 'text', raw: '' });

// An actual plan, PostgreSQL-like: times include the children.
const scanOrders = n('Seq Scan', { object: 'public.orders', est_rows: 1000, actual_rows: 480000, executions: 1, actual_ms: 700, total_cost: 800 });
const scanCustomers = n('Index Scan', { object: 'public.customers', est_rows: 1, actual_rows: 48000, executions: 1, actual_ms: 150, total_cost: 30,
  warnings: ['Estimación de filas errada: 1 estimadas, 48000 reales'] });
const hash = n('Hash', { actual_ms: 160, total_cost: 40, est_rows: 1, actual_rows: 48000, executions: 1 }, [scanCustomers]);
const join = n('Hash Join', { est_rows: 900, actual_rows: 900, executions: 1, actual_ms: 1000, total_cost: 900 }, [scanOrders, hash]);
const sort = n('Sort', { est_rows: 900, actual_rows: 900, executions: 1, actual_ms: 1240, total_cost: 950,
  warnings: ['Sort derramó a disco (external merge)'] }, [join]);
const pg = plan(sort);

test('own time is the operator minus its children, or the engine\'s own figure', () => {
  assert.equal(selfMs(sort), 240);
  assert.equal(selfMs(join), 1000 - 700 - 160);
  assert.equal(selfMs(hash), 10);
  assert.equal(selfMs(n('X', { actual_ms: 5, self_ms: 3 }, [n('Y', { actual_ms: 9 })])), 3);
  // Children that add up to more (parallel workers) don't go negative.
  assert.equal(selfMs(n('Gather', { actual_ms: 10 }, [n('Scan', { actual_ms: 40 })])), 0);
  // A node the engine doesn't time adds up its children.
  assert.equal(inclusiveMs(n('PLAN', {}, [n('A', { actual_ms: 2 }), n('B', { actual_ms: 3 })])), 5);
});

test('shares are of the time when the plan ran, else of the cost', () => {
  assert.deepEqual(basisOf(pg), { kind: 'time', total: 1240 });
  assert.deepEqual(basisOf(plan(sort, false)), { kind: 'cost', total: 950 });
  assert.equal(basisOf(plan(n('Scan'))), null);
});

test('a misestimate: 10 times apart and 100 rows of difference, over every execution', () => {
  assert.equal(misestimateOf(n('A', { est_rows: 10, actual_rows: 50, executions: 1 }), '0'), null);
  assert.equal(misestimateOf(n('A', { est_rows: 1, actual_rows: 99 }), '0'), null);
  assert.deepEqual(misestimateOf(n('A', { est_rows: 1, actual_rows: 500 }), '0'), { key: '0', est: 1, actual: 500, ratio: 500, under: true });
  // Estimated per execution: 10 × 100 loops = 1000, as many as came.
  assert.equal(misestimateOf(n('A', { est_rows: 10, actual_rows: 1000, executions: 100 }), '0'), null);
  assert.equal(misestimateOf(n('A', { est_rows: 10_000, actual_rows: 12 }), '0').under, false);
  assert.equal(misestimateOf(n('A', { est_rows: 1, actual_rows: 0, executions: 0 }), '0'), null);
  const all = misestimates(flatten(sort));
  assert.deepEqual(all.map((m) => m.key), ['0.0.1.0', '0.0.1', '0.0.0']);
});

test('the driver\'s own misestimate warning gives way to the plan\'s', () => {
  assert.deepEqual(nodeWarnings(scanCustomers), []);
  assert.deepEqual(nodeWarnings(sort), ['Sort derramó a disco (external merge)']);
});

test('"Mirá esto primero": the heaviest operator, the worst misestimate, warnings, a big full read', () => {
  const f = findings(pg);
  // The big full read of orders is the hotspot already: not repeated.
  assert.deepEqual(f.map((x) => x.kind), ['hotspot', 'misestimate', 'warning']);
  assert.equal(f[0].key, '0.0.0');
  assert.equal(f[0].basis, 'time');
  assert.equal(Math.round(f[0].share), 56);
  assert.equal(f[1].key, '0.0.1.0');
  assert.equal(f[1].others, 2);
  assert.equal(f[2].text, 'Sort derramó a disco (external merge)');
  assert.equal(findings(pg, 2).length, 2);
});

test('a big full read shows when nothing else points at it', () => {
  const big = n('Seq Scan', { object: 't', actual_rows: 2_000_000, actual_ms: 300 });
  const p = plan(n('Aggregate', { actual_ms: 1000 }, [n('Sort', { actual_ms: 900 }, [big])]));
  const f = findings(p);
  assert.equal(f[0].kind, 'hotspot');
  assert.equal(f[0].key, '0.0');
  assert.deepEqual(f.find((x) => x.kind === 'bigScan'), { kind: 'bigScan', key: '0.0.0', rows: 2_000_000, share: 30 });
});

test('the same warning on several operators is one line, on the heaviest', () => {
  const w = 'Conversión implícita en la columna';
  const p = plan(n('Join', { actual_ms: 100 }, [n('A', { actual_ms: 10, warnings: [w] }), n('B', { actual_ms: 60, warnings: [w] })]));
  const warn = findings(p).filter((x) => x.kind === 'warning');
  assert.deepEqual(warn, [{ kind: 'warning', key: '0.1', text: w, count: 2 }]);
});

test('operators one by one, per table and per kind', () => {
  const one = operatorRows(pg, 'operator');
  assert.equal(one.length, 5);
  assert.equal(one[0].label, 'Seq Scan');
  assert.equal(one[0].ratio, 480);
  const tables = operatorRows(pg, 'object');
  assert.deepEqual(tables.map((r) => r.label), ['public.orders', 'public.customers']);
  const twoScans = plan(n('Append', { actual_ms: 30 }, [
    n('Seq Scan', { object: 'a', actual_ms: 10, actual_rows: 5 }), n('Seq Scan', { object: 'b', actual_ms: 20, actual_rows: 7 }),
  ]));
  const kinds = operatorRows(twoScans, 'kind');
  assert.equal(kinds[0].label, 'Seq Scan');
  assert.equal(kinds[0].count, 2);
  assert.equal(kinds[0].selfMs, 30);
  assert.equal(kinds[0].actualRows, 12);
  assert.deepEqual(kinds[0].keys, ['0.1', '0.0']);
});

test('the flame graph: widths by time, children inside their parent', () => {
  const g = flame(pg);
  assert.equal(g.basis.kind, 'time');
  assert.equal(g.depth, 4);
  const at = (k) => g.blocks.find((b) => b.key === k);
  assert.deepEqual([at('0').x, at('0').w], [0, 1]);
  assert.ok(Math.abs(at('0.0').w - 1000 / 1240) < 1e-9);
  assert.ok(Math.abs(at('0.0.1').x - 700 / 1240) < 1e-9);
  // Parallel children adding up to more share the parent's width.
  const par = flame(plan(n('Gather', { actual_ms: 10 }, [n('A', { actual_ms: 30 }), n('B', { actual_ms: 10 })])));
  const a = par.blocks.find((b) => b.key === '0.0');
  assert.equal(a.w, 0.75);
  assert.equal(flame(plan(n('Scan'), false)), null);
});

test('the layout keeps the keys every view uses', () => {
  const l = layoutTree(pg, new Set(['0.0.1']));
  assert.deepEqual(l.nodes.map((x) => x.key), ['0', '0.0', '0.0.0', '0.0.1']);
  assert.equal(l.nodes[3].hidden, 1);
  assert.equal(nodeAt(sort, '0.0.1.0'), scanCustomers);
  assert.deepEqual(ancestors('0.0.1.0'), ['0', '0.0', '0.0.1']);
});

test('"Ocultar valores": statements', () => {
  assert.equal(maskSql("select * from t1 where dni = 30123456 and nombre = 'Ana' and x = $1 limit 10"),
    'select * from t1 where dni = ? and nombre = ? and x = $1 limit ?');
  assert.equal(maskSql("where c = N'José' and b = 0xFF"), 'where c = ? and b = ?');
});

test('"Ocultar valores": conditions, keeping the plan\'s own figures', () => {
  assert.equal(maskExpr("(status = 'paid'::text)"), '(status = ?::text)');
  assert.equal(maskExpr('(dni = 30123456)'), '(dni = ?)');
  assert.equal(maskExpr('g<5'), 'g<?');
  assert.equal(maskExpr('(id IN (1, 2, 3))'), '(id IN (?))');
  assert.equal(maskExpr('fecha BETWEEN 20250101 AND 20251231'), 'fecha BETWEEN ? AND ?');
  assert.equal(maskExpr("id = ANY ('{1,2,3}'::integer[])"), 'id = ANY (?::integer[])');
  // A text plan's figures stay; its conditions don't.
  assert.equal(maskExpr('Seq Scan on t  (cost=0.00..35.50 rows=2550 width=4) (actual time=0.01..0.02 rows=1 loops=1)', false),
    'Seq Scan on t  (cost=0.00..35.50 rows=2550 width=4) (actual time=0.01..0.02 rows=1 loops=1)');
  assert.equal(maskExpr('Filter: (t.id = 42)', false), 'Filter: (t.id = ?)');
  assert.equal(maskExpr('filter("ID"=42)', false), 'filter("ID"=?)');
  assert.equal(maskExpr("ScanFilter[filterPredicate = (id = BIGINT '42')]", false), 'ScanFilter[filterPredicate = (id = BIGINT ?)]');
});

test('"Ocultar valores": the original plan, by format', () => {
  const json = JSON.stringify([{ Plan: { 'Node Type': 'Seq Scan', Filter: "(email = 'ana@x.com')", 'Plan Rows': 12 } }]);
  const back = JSON.parse(maskRaw(json, 'json'));
  assert.equal(back[0].Plan.Filter, '(email = ?)');
  assert.equal(back[0].Plan['Plan Rows'], 12);
  const mongo = JSON.parse(maskRaw(JSON.stringify({ parsedQuery: { name: { $eq: 'Ana' }, age: { $gt: 30 } }, indexBounds: { name: ['["Ana", "Ana"]'] } }), 'json'));
  assert.deepEqual(mongo.parsedQuery, { name: { $eq: '?' }, age: { $gt: '?' } });
  assert.deepEqual(mongo.indexBounds.name, ['[?, ?]']);
  const xml = '<StmtSimple StatementText="select * from t where id = 42 and n = &apos;Ana&apos;"><Const ConstValue="(42)"/><ColumnReference Column="@p" ParameterCompiledValue="N\'x\'"/><ScalarOperator ScalarString="[t].[n]=N&apos;Ana&apos;"/></StmtSimple>';
  const mx = maskRaw(xml, 'showplan_xml');
  assert.ok(!mx.includes('42') && !mx.includes('Ana') && !mx.includes("N'x'"), mx);
  assert.ok(mx.includes('ConstValue="?"'));
  const text = 'Filter: (dni = 30123456)\n  ->  Seq Scan on t  (cost=0.00..1.00 rows=10 width=4)';
  assert.equal(maskRaw(text, 'text'), 'Filter: (dni = ?)\n  ->  Seq Scan on t  (cost=0.00..1.00 rows=10 width=4)');
});

test('"Ocultar valores": the whole plan; names and figures stay', () => {
  const p = { ...pg, statement: "select * from orders where email = 'ana@x.com'", root: n('Seq Scan', {
    object: 'public.orders', detail: "email = 'ana@x.com'", actual_rows: 3, props: [['Filter', '(id = 7)'], ['Workers', '2']],
  }) };
  const m = maskPlan(p);
  assert.equal(m.statement, 'select * from orders where email = ?');
  assert.equal(m.root.object, 'public.orders');
  assert.equal(m.root.detail, 'email = ?');
  assert.deepEqual(m.root.props, [['Filter', '(id = ?)'], ['Workers', '2']]);
  assert.equal(m.root.actual_rows, 3);
  assert.equal(p.statement.includes('ana@x.com'), true, 'the original stays as it was');
});
