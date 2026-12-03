// The plan to share: the diagram as SVG and the self-contained HTML page.
// Run: `node --test src/composables/planExport.test.mjs` from web/. Not part
// of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// planExport.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files.
register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { diagramSvg, planHtml } = await import('./planExport.ts');
const { layoutTree, maskPlan } = await import('./planInsights.ts');

const n = (op, f = {}, children = []) => ({
  op, detail: '', object: null, total_cost: null, self_cost: null, est_rows: null, actual_rows: null,
  executions: null, actual_ms: null, warnings: [], props: [], children, ...f,
});
const f = {
  tb: (s) => s,
  num: (v, d = 0) => (v === null || v === undefined ? '—' : v.toFixed(d)),
  short: (v) => (v === null || v === undefined ? '—' : String(v)),
};
const plan = {
  statement: "select * from t where email = 'ana@x.com' and a < b",
  actual: true, raw_format: 'text', raw: "Filter: (email = 'ana@x.com')",
  root: n('Hash Join', { actual_ms: 100, actual_rows: 10, est_rows: 10, executions: 1 }, [
    n('Seq Scan', { object: 'public.t&x', actual_ms: 70, actual_rows: 5000, est_rows: 5, executions: 1, warnings: ['Sort derramó a disco'], props: [['Filter', "(email = 'ana@x.com')"]] }),
    n('Index <Scan>', { object: 'public.u', actual_ms: 10, actual_rows: 10, est_rows: 10, executions: 1 }),
  ]),
};
const text = {
  title: 'Plan de ejecución', kind: 'Plan real', summary: '3 operadores · 100 ms', statement: 'Consulta',
  findings: 'Mirá esto primero', findingLines: ['Seq Scan · public.t&x — 60 % del tiempo'], diagram: 'Diagrama',
  operators: 'Operadores', properties: 'Propiedades', raw: 'Plan original',
  columns: ['Operador', 'Objeto', 'Tiempo propio', '%', 'Filas reales', 'Filas estimadas', 'Ejecuciones'],
  fields: { estimated: 'Estimadas', actual: 'Reales', executions: 'Ejecuciones', time: 'Tiempo', selfTime: 'Tiempo propio', cost: 'Costo', warnings: 'Advertencia' },
  footer: 'DBine',
};

test('the diagram as SVG: every card and arrow, the data escaped', () => {
  const layout = layoutTree(plan, new Set());
  const svg = diagramSvg(layout, f, '{{rows}} est.');
  assert.ok(svg.startsWith('<svg xmlns="http://www.w3.org/2000/svg"'));
  assert.equal((svg.match(/marker-end=/g) ?? []).length, 2, "one arrow per child");
  assert.ok(svg.includes('Index &lt;Scan&gt;'));
  assert.ok(svg.includes('public.t&amp;x'));
  assert.ok(!svg.includes('<Scan>'));
  assert.ok(svg.includes('70%'), 'the scan\'s own share');
  assert.ok(svg.includes('⚠'));
});

test('collapsed parts are left out and counted', () => {
  const svg = diagramSvg(layoutTree(plan, new Set(['0'])), f, '{{rows}} est.');
  assert.ok(!svg.includes('Seq Scan'));
  assert.ok(svg.includes('+2'));
});

test('the HTML page: self-contained, every section, the data escaped', () => {
  const svg = diagramSvg(layoutTree(plan, new Set()), f, '{{rows}} est.');
  const html = planHtml(plan, svg, text, f, 'es');
  assert.ok(html.startsWith('<!doctype html>'));
  assert.ok(!/<script|<link|src=/i.test(html), 'no scripts or outside files');
  assert.ok(html.includes('<html lang="es">'));
  assert.ok(html.includes('Mirá esto primero'));
  assert.equal((html.match(/<tr>/g) ?? []).length, 4, 'a heading row and one per operator');
  assert.equal((html.match(/<details>/g) ?? []).length, 4, 'each operator and the original plan');
  assert.ok(html.includes('a &lt; b'));
  assert.ok(html.includes('Sort derramó a disco'));
});

test('"Ocultar valores" leaves no value in the page', () => {
  const masked = maskPlan(plan);
  const html = planHtml(masked, diagramSvg(layoutTree(masked, new Set()), f, '{{rows}} est.'), { ...text, findingLines: [] }, f, 'es');
  assert.ok(!html.includes('ana@x.com'), 'statement, properties and original plan masked');
  assert.ok(html.includes('public.t&amp;x'), 'names stay');
});
