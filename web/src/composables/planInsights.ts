import type { Plan, PlanNode } from '../api/types';

// What the plan says, read once for every engine from the normalized tree
// (dbine_driver::PlanNode): each operator's own time and cost, the rows that
// were far from the estimate, what to look at first, the totals per
// operator, table or kind, the flame graph's blocks, the diagram's layout
// and "Ocultar valores". No runtime imports: tested by
// planInsights.test.mjs.

/** An operator with its place in the tree. Keys are the path of child
 *  indexes from the root ('0', '0.1', '0.1.0'), the same in every view. */
export interface Op {
  node: PlanNode;
  key: string;
  depth: number;
  parent: string | null;
}

export function flatten(root: PlanNode): Op[] {
  const out: Op[] = [];
  const walk = (node: PlanNode, key: string, depth: number, parent: string | null) => {
    out.push({ node, key, depth, parent });
    node.children.forEach((c, i) => walk(c, `${key}.${i}`, depth + 1, key));
  };
  walk(root, '0', 0, null);
  return out;
}

/** The operator at `key`, or null. */
export function nodeAt(root: PlanNode, key: string): PlanNode | null {
  let n: PlanNode | undefined = root;
  for (const i of key.split('.').slice(1)) n = n?.children[Number(i)];
  return n ?? null;
}

/** The keys above `key`, root first ('0.1.2' → ['0', '0.1']). */
export function ancestors(key: string): string[] {
  const parts = key.split('.');
  return parts.slice(1).map((_, i) => parts.slice(0, i + 1).join('.'));
}

// -- time and cost ---------------------------------------------------------------------

/** Time in this operator and below it: the engine's figure, else (a node
 *  the engine doesn't time) the sum of its children's; null when nothing
 *  below has a time either. */
export function inclusiveMs(n: PlanNode): number | null {
  if (n.actual_ms !== null && n.actual_ms !== undefined) return n.actual_ms;
  let sum: number | null = null;
  for (const c of n.children) {
    const v = inclusiveMs(c);
    if (v !== null) sum = (sum ?? 0) + v;
  }
  return sum;
}

/** Time in this operator alone: the engine's own figure, else its time
 *  minus its children's. Clamped at zero: parallel workers and per-loop
 *  figures can make children add up to more than their parent. */
export function selfMs(n: PlanNode): number | null {
  if (n.self_ms !== null && n.self_ms !== undefined) return Math.max(0, n.self_ms);
  if (n.actual_ms === null || n.actual_ms === undefined) return null;
  const below = n.children.reduce((a, c) => a + (inclusiveMs(c) ?? 0), 0);
  return Math.max(0, n.actual_ms - below);
}

/** Cost of this operator alone (the engine's, else its subtree's minus its
 *  children's), clamped at zero: per-loop inner costs (PostgreSQL, MySQL)
 *  can make it negative. */
export function selfCost(n: PlanNode): number | null {
  const raw = n.self_cost ?? (n.total_cost !== null
    ? n.total_cost - n.children.reduce((a, c) => a + (c.total_cost ?? 0), 0)
    : null);
  return raw === null ? null : Math.max(0, raw);
}

/** What shares are a share of: the time when the plan ran and reports it,
 *  else the optimizer's cost; null when it has neither. */
export interface Basis { kind: 'time' | 'cost'; total: number }

export function basisOf(plan: Plan): Basis | null {
  const ms = plan.actual ? inclusiveMs(plan.root) : null;
  if (ms !== null && ms > 0) return { kind: 'time', total: ms };
  const cost = plan.root.total_cost ?? plan.root.children.reduce((a, c) => a + (c.total_cost ?? 0), 0);
  if (cost > 0) return { kind: 'cost', total: cost };
  return null;
}

/** This operator's own part of the plan, 0–100, by `basis`. */
export function selfShare(n: PlanNode, basis: Basis | null): number | null {
  if (!basis) return null;
  const v = basis.kind === 'time' ? selfMs(n) : selfCost(n);
  return v === null ? null : Math.min(100, (v / basis.total) * 100);
}

/** The rows estimated for all the operator's executions (engines estimate
 *  per execution). */
export function estimatedTotal(n: PlanNode): number | null {
  return n.est_rows !== null ? n.est_rows * Math.max(1, n.executions ?? 1) : null;
}

/** The rows that went through the operator: actual, else estimated. */
export function rowsThrough(n: PlanNode): number {
  return n.actual_rows ?? estimatedTotal(n) ?? 0;
}

// -- estimates far from reality ---------------------------------------------------------

/** The same rule the drivers used: 10 times or more apart, and at least 100
 *  rows of difference. */
export const MISESTIMATE_FACTOR = 10;
export const MISESTIMATE_MIN_GAP = 100;

/** The text drivers put in an operator's warnings for the same thing
 *  (`Estimación de filas errada: …`): the plan shows its own instead. */
const DRIVER_MISESTIMATE = 'Estimación de filas errada:';

export interface Misestimate {
  key: string;
  /** Estimated rows for all executions. */
  est: number;
  actual: number;
  /** How many times apart (≥ 10). */
  ratio: number;
  /** More rows came than were estimated (the costlier mistake). */
  under: boolean;
}

export function misestimateOf(n: PlanNode, key: string): Misestimate | null {
  const est = estimatedTotal(n);
  const actual = n.actual_rows;
  if (est === null || actual === null || n.executions === 0) return null;
  const hi = Math.max(est, actual);
  const lo = Math.min(est, actual);
  if (hi - lo < MISESTIMATE_MIN_GAP || hi < MISESTIMATE_FACTOR * Math.max(lo, 1)) return null;
  return { key, est, actual, ratio: hi / Math.max(lo, 1), under: actual > est };
}

/** Every misestimate in the plan, the worst first; on a tie the deeper one,
 *  where the mistake starts (the operators above inherit it). */
export function misestimates(ops: Op[]): Misestimate[] {
  const depth = (k: string) => k.split('.').length;
  return ops
    .map((o) => misestimateOf(o.node, o.key))
    .filter((m): m is Misestimate => m !== null)
    .sort((a, b) => b.ratio - a.ratio || Math.abs(b.actual - b.est) - Math.abs(a.actual - a.est) || depth(b.key) - depth(a.key));
}

/** The operator's warnings from the driver, without the misestimate one
 *  (the plan shows its own, translated, with what to do about it). */
export function nodeWarnings(n: PlanNode): string[] {
  return n.warnings.filter((w) => !w.startsWith(DRIVER_MISESTIMATE));
}

// -- what each operator is --------------------------------------------------------------

export interface Category { icon: string; tone: 'root' | 'write' | 'seek' | 'scan' | 'join' | 'order' | 'calc' }

export function category(op: string): Category {
  const o = op.toLowerCase();
  if (/^(select|insert|update|delete|merge|statement|query|plan|with)\b/.test(o) && !/scan|seek/.test(o)) return { icon: 'document', tone: 'root' };
  if (/insert|update|delete|write|upsert|merge/.test(o)) return { icon: 'edit', tone: 'write' };
  if (/lookup/.test(o)) return { icon: 'key', tone: 'seek' };
  if (/seek|index (only )?scan|index range|bitmap|ixscan|get ?item|key/.test(o)) return { icon: 'aim', tone: 'seek' };
  if (/scan|full|table access|collscan|search|read/.test(o)) return { icon: 'search', tone: 'scan' };
  if (/loop|hash|merge|join|lookup|nested/.test(o)) return { icon: 'connection', tone: 'join' };
  if (/sort|order|top|limit/.test(o)) return { icon: 'sort', tone: 'order' };
  if (/aggregate|group|count|distinct|window/.test(o)) return { icon: 'histogram', tone: 'order' };
  if (/filter|where|predicate/.test(o)) return { icon: 'filter', tone: 'calc' };
  if (/parallel|gather|exchange|repartition|shuffle|remote|broadcast/.test(o)) return { icon: 'share', tone: 'calc' };
  if (/spool|material|cache|buffer/.test(o)) return { icon: 'box', tone: 'calc' };
  return { icon: 'cpu', tone: 'calc' };
}

// -- "Mirá esto primero" --------------------------------------------------------------------

/** The operator taking most of the plan: shown from this share up. */
export const HOTSPOT_MIN_SHARE = 15;
/** A full read worth a line: this many rows… */
export const BIG_SCAN_ROWS = 100_000;
/** …and this share of the plan. */
export const BIG_SCAN_MIN_SHARE = 10;

export type Finding =
  /** The operator with the largest own share of the time (or cost). */
  | { kind: 'hotspot'; key: string; share: number; basis: Basis['kind']; value: number }
  /** The worst misestimate; `others`: how many more there are. */
  | { kind: 'misestimate'; key: string; est: number; actual: number; ratio: number; under: boolean; others: number }
  /** A driver warning (spill, implicit conversion, missing index…), on the
   *  heaviest of the `count` operators that have it. */
  | { kind: 'warning'; key: string; text: string; count: number }
  /** A full read of many rows that weighs in the plan. */
  | { kind: 'bigScan'; key: string; rows: number; share: number | null };

/** What to look at first, by impact: the operator that takes most, the
 *  worst misestimate, the driver's warnings (on the heaviest operators
 *  first) and a big full read; at most `max`. */
export function findings(plan: Plan, max = 5): Finding[] {
  const ops = flatten(plan.root);
  const basis = basisOf(plan);
  const share = new Map(ops.map((o) => [o.key, selfShare(o.node, basis)]));
  const out: Finding[] = [];

  if (basis && ops.length > 1) {
    let best: Op | null = null;
    for (const o of ops) if ((share.get(o.key) ?? 0) > (best ? share.get(best.key) ?? 0 : 0)) best = o;
    const s = best ? share.get(best.key) ?? 0 : 0;
    if (best && s >= HOTSPOT_MIN_SHARE) {
      const value = (basis.kind === 'time' ? selfMs(best.node) : selfCost(best.node)) ?? 0;
      out.push({ kind: 'hotspot', key: best.key, share: s, basis: basis.kind, value });
    }
  }

  const off = misestimates(ops);
  if (off.length) {
    const m = off[0];
    out.push({ kind: 'misestimate', key: m.key, est: m.est, actual: m.actual, ratio: m.ratio, under: m.under, others: off.length - 1 });
  }

  const byText = new Map<string, { key: string; weight: number; count: number }>();
  for (const o of ops) {
    for (const text of new Set(nodeWarnings(o.node))) {
      const w = share.get(o.key) ?? 0;
      const g = byText.get(text);
      if (!g) byText.set(text, { key: o.key, weight: w, count: 1 });
      else {
        g.count += 1;
        if (w > g.weight) { g.key = o.key; g.weight = w; }
      }
    }
  }
  [...byText.entries()]
    .sort((a, b) => b[1].weight - a[1].weight || b[1].count - a[1].count)
    .forEach(([text, g]) => out.push({ kind: 'warning', key: g.key, text, count: g.count }));

  const flagged = new Set(out.map((f) => f.key));
  const scans = ops
    .filter((o) => category(o.node.op).tone === 'scan' && !flagged.has(o.key) && rowsThrough(o.node) >= BIG_SCAN_ROWS)
    .filter((o) => !basis || (share.get(o.key) ?? 0) >= BIG_SCAN_MIN_SHARE)
    .sort((a, b) => rowsThrough(b.node) - rowsThrough(a.node));
  if (scans.length) out.push({ kind: 'bigScan', key: scans[0].key, rows: rowsThrough(scans[0].node), share: share.get(scans[0].key) ?? null });

  return out.slice(0, max);
}

// -- "Operadores": totals per operator, table or kind -------------------------------------

export type GroupBy = 'operator' | 'object' | 'kind';

export interface OpRow {
  /** Operator (with its detail), table or kind. */
  label: string;
  object: string | null;
  /** The operators it adds up, the heaviest first (the one "Ir" goes to). */
  keys: string[];
  count: number;
  selfMs: number | null;
  selfCost: number | null;
  /** Own share of the plan, 0–100. */
  share: number | null;
  actualRows: number | null;
  estRows: number | null;
  executions: number | null;
  /** The worst misestimate among them (times apart), or null. */
  ratio: number | null;
}

const add = (a: number | null, b: number | null) => (b === null ? a : (a ?? 0) + b);

/** The plan's operators one by one, or added up per table or per kind of
 *  operator, the heaviest first. Operators that read no table are left out
 *  of the per-table totals. */
export function operatorRows(plan: Plan, by: GroupBy): OpRow[] {
  const ops = flatten(plan.root);
  const basis = basisOf(plan);
  const groups = new Map<string, OpRow & { weights: Map<string, number> }>();
  for (const o of ops) {
    const n = o.node;
    if (by === 'object' && !n.object) continue;
    const id = by === 'operator' ? o.key : by === 'object' ? n.object! : n.op;
    let g = groups.get(id);
    if (!g) {
      g = {
        label: by === 'object' ? n.object! : n.op,
        object: by === 'kind' ? null : n.object,
        keys: [], count: 0, selfMs: null, selfCost: null, share: null,
        actualRows: null, estRows: null, executions: null, ratio: null, weights: new Map(),
      };
      groups.set(id, g);
    }
    const s = selfShare(n, basis);
    g.keys.push(o.key);
    g.weights.set(o.key, s ?? rowsThrough(n));
    g.count += 1;
    g.selfMs = add(g.selfMs, selfMs(n));
    g.selfCost = add(g.selfCost, selfCost(n));
    g.share = add(g.share, s);
    g.actualRows = add(g.actualRows, n.actual_rows);
    g.estRows = add(g.estRows, estimatedTotal(n));
    g.executions = add(g.executions, n.executions);
    const m = misestimateOf(n, o.key);
    if (m) g.ratio = Math.max(g.ratio ?? 0, m.ratio);
  }
  return [...groups.values()]
    .map(({ weights, ...row }) => ({
      ...row,
      share: row.share === null ? null : Math.min(100, row.share),
      keys: [...row.keys].sort((a, b) => (weights.get(b) ?? 0) - (weights.get(a) ?? 0)),
    }))
    .sort((a, b) => (b.share ?? -1) - (a.share ?? -1) || (b.actualRows ?? b.estRows ?? 0) - (a.actualRows ?? a.estRows ?? 0));
}

// -- "Tiempo": the flame graph --------------------------------------------------------------

export interface FlameBlock {
  key: string;
  depth: number;
  /** Left edge and width, as fractions of the whole plan (0–1). */
  x: number;
  w: number;
  /** Time (or cost) of the operator and below it. */
  value: number;
  /** Its own part, and that as a share of the plan (0–100). */
  self: number;
  share: number;
}

/** The plan as nested blocks, each as wide as its time (or cost) with what
 *  it feeds above it: the root on top, its inputs below. When children add
 *  up to more than their parent (parallel work), they share its width in
 *  proportion. Null when the plan has neither time nor cost. */
export function flame(plan: Plan): { blocks: FlameBlock[]; basis: Basis; depth: number } | null {
  const basis = basisOf(plan);
  if (!basis) return null;
  const weight = (n: PlanNode): number => {
    if (basis.kind === 'time') return inclusiveMs(n) ?? 0;
    return n.total_cost ?? n.children.reduce((a, c) => a + weight(c), 0);
  };
  const blocks: FlameBlock[] = [];
  let depth = 0;
  const place = (n: PlanNode, key: string, d: number, x: number, w: number) => {
    const value = weight(n);
    const kids = n.children.map(weight);
    const below = kids.reduce((a, v) => a + v, 0);
    const own = basis.kind === 'time' ? selfMs(n) ?? Math.max(0, value - below) : selfCost(n) ?? Math.max(0, value - below);
    blocks.push({ key, depth: d, x, w, value, self: own, share: Math.min(100, (own / basis.total) * 100) });
    depth = Math.max(depth, d + 1);
    const span = Math.max(value, below);
    if (span <= 0) return;
    let cx = x;
    n.children.forEach((c, i) => {
      const cw = (w * kids[i]) / span;
      place(c, `${key}.${i}`, d + 1, cx, cw);
      cx += cw;
    });
  };
  place(plan.root, '0', 0, 0, 1);
  return { blocks, basis, depth };
}

// -- the diagram's layout -------------------------------------------------------------------

export const NODE_W = 212;
export const NODE_H = 104;
export const GAP_X = 104;
export const GAP_Y = 26;

export interface Laid {
  node: PlanNode;
  key: string;
  x: number;
  y: number;
  parent: Laid | null;
  /** Own share of the plan (time or cost), 0–100. */
  pct: number | null;
  /** Operators hidden below it (collapsed). */
  hidden: number;
  /** On the costliest path from the root. */
  hot: boolean;
}

/** The arrow from a child's left edge to its parent's right edge, with
 *  rounded elbows. */
export function edgePath(c: Laid): string {
  const p = c.parent!;
  const x1 = c.x;
  const y1 = c.y + NODE_H / 2;
  const x2 = p.x + NODE_W + 7;
  const y2 = p.y + NODE_H / 2;
  const mid = x2 + (x1 - x2) / 2;
  if (Math.abs(y1 - y2) < 1) return `M ${x1} ${y1} H ${x2}`;
  const r = Math.min(10, Math.abs(y1 - y2) / 2, (x1 - x2) / 2);
  const s = y1 > y2 ? -1 : 1;
  return `M ${x1} ${y1} H ${mid + r} Q ${mid} ${y1} ${mid} ${y1 + s * r} V ${y2 - s * r} Q ${mid} ${y2} ${mid - r} ${y2} H ${x2}`;
}

/** An arrow as thick as the rows through it, on a log scale up to the
 *  plan's most. */
export function edgeWidth(rows: number, maxRows: number): number {
  return 1.25 + 7 * (Math.log10(rows + 1) / Math.log10(Math.max(1, maxRows) + 1));
}

/** How heavy an operator is, for its colour. */
export function severity(pct: number | null): 'none' | 'low' | 'mid' | 'high' {
  if (pct === null) return 'none';
  if (pct >= 50) return 'high';
  if (pct >= 20) return 'mid';
  return 'low';
}

function countBelow(n: PlanNode): number {
  return n.children.reduce((a, c) => a + 1 + countBelow(c), 0);
}

/** The costliest root-to-leaf path (by subtree cost, else time, else rows). */
export function hotKeys(root: PlanNode): Set<string> {
  const weight = (n: PlanNode) => n.total_cost ?? inclusiveMs(n) ?? n.actual_rows ?? n.est_rows ?? 0;
  const keys = new Set<string>(['0']);
  let n = root;
  let key = '0';
  while (n.children.length) {
    let best = 0;
    n.children.forEach((c, i) => { if (weight(c) > weight(n.children[best])) best = i; });
    key = `${key}.${best}`;
    keys.add(key);
    n = n.children[best];
  }
  return keys;
}

/** The SSMS-style tree: the statement on the left, the operators feeding it
 *  to the right, each parent centered on its children; `collapsed` subtrees
 *  hidden. */
export function layoutTree(plan: Plan, collapsed: Set<string>): { nodes: Laid[]; width: number; height: number } {
  const basis = basisOf(plan);
  const hot = hotKeys(plan.root);
  const nodes: Laid[] = [];
  let nextY = 0;
  const place = (node: PlanNode, depth: number, parent: Laid | null, key: string): Laid => {
    const me: Laid = {
      node, key, parent, x: depth * (NODE_W + GAP_X), y: 0,
      pct: selfShare(node, basis),
      hidden: collapsed.has(key) ? countBelow(node) : 0,
      hot: hot.has(key),
    };
    nodes.push(me);
    const kids = collapsed.has(key) ? [] : node.children;
    if (!kids.length) {
      me.y = nextY;
      nextY += NODE_H + GAP_Y;
    } else {
      const placed = kids.map((c, i) => place(c, depth + 1, me, `${key}.${i}`));
      me.y = (placed[0].y + placed[placed.length - 1].y) / 2;
    }
    return me;
  };
  place(plan.root, 0, null, '0');
  return {
    nodes,
    width: Math.max(...nodes.map((n) => n.x)) + NODE_W,
    height: Math.max(...nodes.map((n) => n.y)) + NODE_H,
  };
}

// -- "Ocultar valores" ----------------------------------------------------------------------

const STRING = /[EeNn]?'(?:[^']|'')*'/g;
const COMPARE = '(?:<>|!=|<=|>=|=|<|>)';
const NUMBER = '-?\\d+(?:\\.\\d+)?(?:[eE][+-]?\\d+)?';

/** Lists of literals, `BETWEEN a AND b` and `LIKE`'s argument, in an
 *  expression whose strings are already `?`. */
function maskLists(s: string): string {
  return s
    .replace(new RegExp(`\\b(IN\\s*\\()\\s*(?:\\?|${NUMBER})(?:\\s*,\\s*(?:\\?|${NUMBER}))*\\s*\\)`, 'gi'), '$1?)')
    .replace(new RegExp(`\\b(BETWEEN\\s+)${NUMBER}(\\s+AND\\s+)${NUMBER}\\b`, 'gi'), '$1?$2?');
}

/** A statement's values out: strings, numbers (not inside names like `t1`
 *  or `$1`) and hex literals become `?`; the rest as it was written. */
export function maskSql(text: string): string {
  return text
    .replace(STRING, '?')
    .replace(/\b0x[0-9a-f]+\b/gi, '?')
    .replace(/(?<![\w@$.:#])-?\d+(?:\.\d+)?(?:e[+-]?\d+)?\b/gi, '?');
}

/** An expression's values out (a filter, a join or index condition): its
 *  strings, and numbers compared with something. `strict`: also when the
 *  comparison has no spaces around it (`g<5`, as in JSON plans); without
 *  it, only with spaces or after a quoted name (`"ID"=42`, Oracle), so a
 *  text plan's `rows=2550 loops=1` stay. */
export function maskExpr(text: string, strict = true): string {
  const s = text.replace(STRING, '?');
  const spaced = new RegExp(`(\\s${COMPARE}\\s*|${COMPARE}\\s+)\\(?(${NUMBER})\\b`, 'g');
  const quoted = new RegExp(`(["\\]\`]\\s*${COMPARE}\\s*)\\(?(${NUMBER})\\b`, 'g');
  const tight = new RegExp(`([\\w"\\]\`)]\\s*${COMPARE}\\s*)\\(?(${NUMBER})\\b`, 'g');
  let out = s.replace(spaced, (m, op: string, num: string) => m.replace(num, '?'));
  out = out.replace(strict ? tight : quoted, (m, op: string, num: string) => m.replace(num, '?'));
  return maskLists(out);
}

/** A JSON plan with the values out of its strings, and MongoDB's operator
 *  values (`{"$eq": "Ana"}`) and index bounds gone; numbers that are the
 *  plan's own figures stay. Not JSON: masked as text. */
function maskJson(raw: string): string {
  let doc: unknown;
  try { doc = JSON.parse(raw); } catch { return maskText(raw); }
  const walk = (v: unknown, key: string, inValues: boolean): unknown => {
    if (Array.isArray(v)) return v.map((x) => walk(x, key, inValues));
    if (v && typeof v === 'object') {
      return Object.fromEntries(Object.entries(v as Record<string, unknown>).map(([k, x]) => [k, walk(x, k, inValues || /bounds/i.test(k))]));
    }
    if (typeof v === 'string') {
      if (key.startsWith('$')) return '?';
      if (inValues) return v.replace(/"(?:[^"\\]|\\.)*"/g, '?').replace(new RegExp(`(?<![\\w$])${NUMBER}\\b`, 'g'), '?');
      return maskExpr(v);
    }
    if (typeof v === 'number' && key.startsWith('$')) return '?';
    return v;
  };
  return JSON.stringify(walk(doc, '', false), null, 2);
}

/** SQL Server's showplan: constants, parameter values and the statement's
 *  text inside its attributes. */
function maskXml(raw: string): string {
  return raw
    .replace(/\b(ConstValue|ParameterCompiledValue|ParameterRuntimeValue)="[^"]*"/g, '$1="?"')
    .replace(/\b(StatementText)="([^"]*)"/g, (_, k: string, v: string) => `${k}="${maskSql(v.replace(/&apos;/g, "'")).replace(/'/g, '&apos;')}"`)
    .replace(/\b(ScalarString)="([^"]*)"/g, (_, k: string, v: string) => `${k}="${maskExpr(v.replace(/&apos;/g, "'")).replace(/'/g, '&apos;')}"`);
}

/** A text plan line by line, leaving its figures (`rows=2550`). */
function maskText(raw: string): string {
  return raw.split('\n').map((l) => maskExpr(l, false)).join('\n');
}

/** The engine's own plan with its values out, by format. */
export function maskRaw(raw: string, format: string): string {
  if (!raw) return raw;
  if (format === 'json' || /^\s*[[{]/.test(raw)) return maskJson(raw);
  if (format === 'showplan_xml' || /^\s*</.test(raw)) return maskXml(raw);
  return maskText(raw);
}

/** A copy of the plan without the data in it, to share: the statement's
 *  literals, the values in conditions (operator texts, details,
 *  properties, warnings) and in the original plan become `?`. Names of
 *  tables, columns and indexes, and the plan's figures, stay. */
export function maskPlan(plan: Plan): Plan {
  const node = (n: PlanNode): PlanNode => ({
    ...n,
    op: maskExpr(n.op, false),
    detail: maskExpr(n.detail),
    warnings: n.warnings.map((w) => maskExpr(w, false)),
    props: n.props.map(([k, v]) => [k, maskExpr(v)] as [string, string]),
    children: n.children.map(node),
  });
  return { ...plan, statement: maskSql(plan.statement), root: node(plan.root), raw: maskRaw(plan.raw, plan.raw_format) };
}
