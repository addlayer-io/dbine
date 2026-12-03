import type { Plan, PlanNode } from '../api/types';
import { escapeHtml } from './escapeHtml';
import {
  category, edgePath, edgeWidth, estimatedTotal, flatten, GAP_X, NODE_H, NODE_W, nodeWarnings, operatorRows,
  rowsThrough, selfMs, severity, type Laid,
} from './planInsights';

// The plan to share: the diagram as a standalone SVG (also the PNG's
// source) and a self-contained HTML page with the findings, the operators
// and their properties. Light colours, whatever the app's theme, so it
// reads in a mail or a document. Texts come translated from the caller.
// No runtime imports but its siblings: tested by planExport.test.mjs.

/** How the caller writes numbers and the driver's texts. */
export interface ExportFormat {
  /** A driver text (Spanish msgid) in the UI language. */
  tb: (s: string) => string;
  /** A number with `digits` decimals at most, in the UI locale; '—' for null. */
  num: (v: number | null | undefined, digits?: number) => string;
  /** A number in short form (12 k, 1,2 M). */
  short: (v: number | null | undefined) => string;
}

const INK = {
  bg: '#ffffff', card: '#ffffff', line: '#d5d9df', hot: '#d4861c', edge: '#a7acb4', text: '#1f2328',
  dim: '#5f6670', obj: '#2c5aa0', bar: '#e9ecef', low: '#3b82c4', mid: '#d99a1e', high: '#d1453b', warn: '#b7791f',
};
const TONE: Record<string, string> = {
  root: '#3b82c4', write: '#d1453b', seek: '#2f8a6e', scan: '#b7791f', join: '#7c5cc4', order: '#3d7f9e', calc: '#6b7280',
};
const SANS = "-apple-system, 'Segoe UI', system-ui, sans-serif";
const MONO = "ui-monospace, 'SF Mono', Menlo, Consolas, monospace";

const x = escapeHtml;
/** Cut to `max` characters with an ellipsis (SVG text doesn't wrap). */
function clip(s: string, max: number): string {
  return s.length > max ? s.slice(0, max - 1) + '…' : s;
}

/** The rows line of a card: actual / estimated, or the estimate alone. */
function rowsText(n: PlanNode, f: ExportFormat, estimatedShort: string): string {
  const est = estimatedTotal(n);
  if (n.actual_rows !== null) return `${f.short(n.actual_rows)} / ${f.short(est)}`;
  return est !== null ? estimatedShort.replace('{{rows}}', f.short(est)) : '';
}

/** The diagram as it is laid out (collapsed parts left out), as SVG.
 *  `estimatedShort`: the "{{rows}} est." text. */
export function diagramSvg(layout: { nodes: Laid[]; width: number; height: number }, f: ExportFormat, estimatedShort: string): string {
  const pad = 24;
  const w = layout.width + pad * 2 + 16;
  const h = layout.height + pad * 2;
  const maxRows = Math.max(1, ...layout.nodes.map((n) => rowsThrough(n.node)));
  const out: string[] = [];
  out.push(`<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" font-family="${x(SANS)}">`);
  out.push(`<rect width="100%" height="100%" fill="${INK.bg}"/>`);
  out.push(`<defs><marker id="a" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="3.2" markerHeight="3.2" orient="auto-start-reverse"><path d="M 10 0 L 0 5 L 10 10 z" fill="${INK.edge}"/></marker>`
    + `<marker id="ah" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="3.2" markerHeight="3.2" orient="auto-start-reverse"><path d="M 10 0 L 0 5 L 10 10 z" fill="${INK.hot}"/></marker></defs>`);
  out.push(`<g transform="translate(${pad} ${pad})">`);
  for (const n of layout.nodes) {
    if (!n.parent) continue;
    const rows = rowsThrough(n.node);
    out.push(`<path d="${edgePath(n)}" fill="none" stroke="${n.hot ? INK.hot : INK.edge}" stroke-width="${edgeWidth(rows, maxRows).toFixed(2)}" stroke-linecap="round" marker-end="url(#${n.hot ? 'ah' : 'a'})"/>`);
    if (rows > 0) out.push(`<text x="${n.x - 10}" y="${n.y + NODE_H / 2 - 8}" text-anchor="end" font-size="10.5" font-family="${x(MONO)}" fill="${INK.dim}">${x(f.short(rows))}</text>`);
  }
  for (const n of layout.nodes) {
    const node = n.node;
    const tone = TONE[category(node.op).tone];
    const sev = severity(n.pct);
    const bar = sev === 'high' ? INK.high : sev === 'mid' ? INK.mid : INK.low;
    const ms = selfMs(node);
    out.push(`<g transform="translate(${n.x} ${n.y})">`);
    out.push(`<rect width="${NODE_W}" height="${NODE_H}" rx="8" fill="${INK.card}" stroke="${n.hot ? INK.hot : INK.line}"/>`);
    out.push(`<rect x="11" y="9" width="26" height="26" rx="6" fill="${tone}" fill-opacity="0.16"/><circle cx="24" cy="22" r="5" fill="${tone}"/>`);
    out.push(`<text x="45" y="22" font-size="12.5" font-weight="600" fill="${INK.text}">${x(clip(f.tb(node.op), 22))}</text>`);
    if (node.detail) out.push(`<text x="45" y="36" font-size="11" fill="${INK.dim}">${x(clip(f.tb(node.detail), 26))}</text>`);
    if (nodeWarnings(node).length) out.push(`<text x="${NODE_W - 12}" y="22" text-anchor="end" font-size="13" fill="${INK.warn}">⚠</text>`);
    if (node.object) out.push(`<text x="11" y="54" font-size="10.5" font-family="${x(MONO)}" fill="${INK.obj}">${x(clip(node.object, 32))}</text>`);
    out.push(`<rect x="11" y="66" width="${NODE_W - 64}" height="5" rx="2.5" fill="${INK.bar}"/>`);
    if (n.pct !== null) out.push(`<rect x="11" y="66" width="${((NODE_W - 64) * Math.min(100, n.pct)) / 100}" height="5" rx="2.5" fill="${bar}"/>`);
    out.push(`<text x="${NODE_W - 11}" y="72" text-anchor="end" font-size="12" font-weight="700" fill="${sev === 'high' ? INK.high : INK.text}">${n.pct !== null ? x(f.num(n.pct, 0)) + '%' : ''}</text>`);
    out.push(`<text x="11" y="92" font-size="10.5" fill="${INK.dim}">${x(rowsText(node, f, estimatedShort))}</text>`);
    if (ms !== null) out.push(`<text x="${NODE_W - 11}" y="92" text-anchor="end" font-size="10.5" fill="${INK.dim}">${x(f.num(ms, 1))} ms</text>`);
    if (n.hidden) out.push(`<text x="${NODE_W + GAP_X / 4}" y="${NODE_H / 2 + 4}" font-size="11" font-weight="600" fill="${INK.dim}">+${n.hidden}</text>`);
    out.push('</g>');
  }
  out.push('</g></svg>');
  return out.join('\n');
}

/** The page's texts, translated by the caller. */
export interface ReportText {
  title: string;
  kind: string;
  /** "14 operadores · 1.240 ms" and the like. */
  summary: string;
  statement: string;
  findings: string;
  findingLines: string[];
  diagram: string;
  operators: string;
  properties: string;
  raw: string;
  /** Column headings of the operators table, in order: operator, object,
   *  own time, share, actual rows, estimated rows, executions. */
  columns: [string, string, string, string, string, string, string];
  /** Labels of each operator's figures. */
  fields: { estimated: string; actual: string; executions: string; time: string; selfTime: string; cost: string; warnings: string };
  footer: string;
}

/** A self-contained page (no scripts, no outside files) with the plan, to
 *  send or keep. Pass a masked plan for "Ocultar valores". */
export function planHtml(plan: Plan, svg: string, text: ReportText, f: ExportFormat, lang: string): string {
  // In the tree's order, so the indentation reads as the plan.
  const order = new Map(flatten(plan.root).map((o, i) => [o.key, i]));
  const rows = operatorRows(plan, 'operator').sort((a, b) => order.get(a.keys[0])! - order.get(b.keys[0])!);
  const ops = new Map(flatten(plan.root).map((o) => [o.key, o]));
  const td = (v: string, num = false) => `<td${num ? ' class="n"' : ''}>${x(v)}</td>`;
  const table = rows.map((r) => {
    const o = ops.get(r.keys[0])!;
    return `<tr>${td(`${'· '.repeat(o.depth)}${f.tb(r.label)}`)}${td(r.object ?? '')}${td(r.selfMs !== null ? `${f.num(r.selfMs, 1)} ms` : '—', true)}`
      + `${td(r.share !== null ? `${f.num(r.share, 1)} %` : '—', true)}${td(f.num(r.actualRows), true)}${td(f.num(r.estRows, 1), true)}${td(f.num(r.executions), true)}</tr>`;
  }).join('\n');
  const details = flatten(plan.root).map((o) => {
    const n = o.node;
    const dl: [string, string][] = [
      [text.fields.estimated, f.num(n.est_rows, 2)],
      [text.fields.actual, f.num(n.actual_rows)],
      [text.fields.executions, f.num(n.executions)],
      [text.fields.time, n.actual_ms !== null ? `${f.num(n.actual_ms, 3)} ms` : '—'],
      [text.fields.selfTime, selfMs(n) !== null ? `${f.num(selfMs(n), 3)} ms` : '—'],
      [text.fields.cost, f.num(n.total_cost, 4)],
      ...nodeWarnings(n).map((w) => [text.fields.warnings, f.tb(w)] as [string, string]),
      ...n.props.map(([k, v]) => [f.tb(k), f.tb(v)] as [string, string]),
    ];
    const head = [f.tb(n.op), n.detail ? f.tb(n.detail) : '', n.object ?? ''].filter(Boolean).join(' · ');
    return `<details><summary>${x(head)}</summary><dl>${dl.map(([k, v]) => `<dt>${x(k)}</dt><dd>${x(v)}</dd>`).join('')}</dl></details>`;
  }).join('\n');
  const css = `
body{margin:0;padding:24px 32px;font:14px/1.5 ${SANS};color:#1f2328;background:#fff}
h1{font-size:20px;margin:0 0 4px}h2{font-size:15px;margin:28px 0 10px;border-bottom:1px solid #e3e6ea;padding-bottom:4px}
.meta{color:#5f6670;margin:0}pre{font:12px/1.5 ${MONO};background:#f5f6f8;padding:10px 12px;border-radius:6px;white-space:pre-wrap;word-break:break-word}
ol li{margin:3px 0}.diagram{overflow:auto;border:1px solid #e3e6ea;border-radius:8px}.diagram svg{display:block}
table{border-collapse:collapse;font-size:12.5px;width:100%}th,td{text-align:left;padding:4px 8px;border-bottom:1px solid #eef0f3}
th{color:#5f6670;font-weight:600}th.n,td.n{text-align:right;font-variant-numeric:tabular-nums}
details{border-bottom:1px solid #eef0f3;padding:4px 0}summary{cursor:pointer;font-weight:600}
dl{display:grid;grid-template-columns:minmax(140px,30%) 1fr;gap:2px 12px;margin:6px 0 6px 16px;font-size:12.5px}
dt{color:#5f6670}dd{margin:0;font-family:${MONO};word-break:break-word}footer{margin-top:32px;color:#8a9099;font-size:12px}`;
  return `<!doctype html>
<html lang="${x(lang)}">
<head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>${x(text.title)}</title><style>${css}</style></head>
<body>
<h1>${x(text.title)}</h1>
<p class="meta">${x(text.kind)} · ${x(text.summary)}</p>
${plan.statement ? `<h2>${x(text.statement)}</h2>\n<pre>${x(plan.statement)}</pre>` : ''}
${text.findingLines.length ? `<h2>${x(text.findings)}</h2>\n<ol>${text.findingLines.map((l) => `<li>${x(l)}</li>`).join('')}</ol>` : ''}
<h2>${x(text.diagram)}</h2>
<div class="diagram">${svg}</div>
<h2>${x(text.operators)}</h2>
<table><thead><tr>${text.columns.map((c, i) => `<th${i >= 2 ? ' class="n"' : ''}>${x(c)}</th>`).join('')}</tr></thead><tbody>
${table}
</tbody></table>
<h2>${x(text.properties)}</h2>
${details}
${plan.raw ? `<h2>${x(text.raw)}</h2>\n<details><summary>${x(plan.raw_format)}</summary><pre>${x(plan.raw)}</pre></details>` : ''}
<footer>${x(text.footer)}</footer>
</body>
</html>
`;
}
