// The pivot table's data, all pure: the request sent to pivot_aggregate
// (keys and measures, an average split into a sum and a count), the loaded
// rows grouped as the backend groups them, the groups shaped into the table
// (sorted headers, a cut, the "Otros" column, totals), the colour scale,
// the export sheet, the header rows and the virtual window. PivotView.vue
// draws it.
//
// Totals and "Otros" merge the groups' measures, never their results:
// counts and sums add (NULL adds nothing), minimums and maximums fold, and
// an average is the merged sum over the merged count of numbers (the
// client paths count them apart: `GroupStats.numbers`; the server's
// COUNT(c) of a column it can sum counts only numbers).

import type { AggFn, Cell, GroupStats, Measure, ResultColumn } from '../api/types';
import type { PivotSettings, PivotValue } from './pivotSettings';
import { num } from './chartShape';

/** Column values shown; the rest go together in one "Otros" column. */
export const PIVOT_MAX_COLUMNS = 2000;
/** Most groups read (`aggregate::MAX_GROUPS`). */
export const PIVOT_MAX_GROUPS = 100_000;

/** What pivot_aggregate is asked: the keys (row fields, then column fields),
 *  the measures, and per value its measures (`[m]`, or `[sum, count]` for an
 *  average). */
export interface PivotRequest {
  keys: string[];
  measures: Measure[];
  slots: number[][];
}

/** The request for `s`; null without values or with a field twice. */
export function pivotRequest(s: PivotSettings): PivotRequest | null {
  const keys = [...s.rows, ...s.columns];
  if (!s.values.length || new Set(keys).size !== keys.length) return null;
  const measures: Measure[] = [];
  const at = (column: string | null, func: AggFn) => {
    const i = measures.findIndex((m) => m.column === column && m.func === func);
    if (i >= 0) return i;
    measures.push({ column, func });
    return measures.length - 1;
  };
  const slots = s.values.map((v) => (v.func === 'avg' ? [at(v.column, 'sum'), at(v.column, 'count')] : [at(v.column, v.func)]));
  return { keys, measures, slots };
}

/** The groups a pivot shows, and where they came from. */
export interface PivotData {
  groups: GroupStats[];
  /** 'server' / 'client': pivot_aggregate over the whole result; 'loaded':
   *  the rows the pane has. */
  method: 'server' | 'client' | 'loaded';
  rows_scanned: number | null;
  rows_capped: boolean;
  groups_truncated: boolean;
  /** The client path kept at most 200,000 groups in memory and left out the
   *  rows of later ones: any cell may be missing, so no totals. */
  groups_dropped?: boolean;
}

/** One measure's running state, as the backend's client path keeps it. */
interface Acc { count: number; sum: number; nums: number; min: number; max: number }
const newAcc = (): Acc => ({ count: 0, sum: 0, nums: 0, min: 0, max: 0 });
function addTo(a: Acc, v: Cell) {
  if (v === null || v === undefined) return;
  a.count++;
  const n = num(v);
  if (n === null) return;
  if (a.nums === 0) { a.min = n; a.max = n; } else { a.min = Math.min(a.min, n); a.max = Math.max(a.max, n); }
  a.nums++;
  a.sum += n;
}
function valueOf(a: Acc, f: AggFn): number | null {
  if (f === 'count') return a.count;
  if (!a.nums) return null;
  return f === 'sum' ? a.sum : f === 'avg' ? a.sum / a.nums : f === 'min' ? a.min : a.max;
}
const keyText = (v: Cell): string | null => (v === null || v === undefined ? null : String(v));

/** The loaded rows grouped by `req`'s keys as pivot_aggregate groups them:
 *  a key is the cell as `String(v)` gives it (null: NULL), COUNT(*) counts
 *  rows, COUNT(c) non-null cells, the rest only numbers. Sorted by the
 *  keys, then cut to `maxGroups`. */
export function groupLoaded(columns: ResultColumn[], rows: Cell[][], req: PivotRequest, maxGroups = PIVOT_MAX_GROUPS): PivotData {
  const index = (name: string) => columns.findIndex((c) => c.name === name);
  const keys = req.keys.map(index);
  const cols = req.measures.map((m) => (m.column === null ? -1 : index(m.column)));
  const byKey = new Map<string, { keys: (string | null)[]; n: number; accs: Acc[] }>();
  for (const row of rows) {
    const k = keys.map((i) => (i < 0 ? null : keyText(row[i])));
    const id = JSON.stringify(k);
    const g = byKey.get(id) ?? { keys: k, n: 0, accs: cols.map(newAcc) };
    if (!g.n) byKey.set(id, g);
    g.n++;
    cols.forEach((c, m) => addTo(g.accs[m], c < 0 ? (req.measures[m].column === null ? true : null) : row[c]));
  }
  const groups: GroupStats[] = [...byKey.values()]
    .map((g) => ({ keys: g.keys, n: g.n, values: g.accs.map((a, m) => valueOf(a, req.measures[m].func)), numbers: g.accs.map((a) => a.nums) }))
    .sort((a, b) => compareKeys(a.keys, b.keys));
  if (!req.keys.length && !groups.length) {
    groups.push({ keys: [], n: 0, values: req.measures.map((m) => valueOf(newAcc(), m.func)), numbers: req.measures.map(() => 0) });
  }
  const truncated = groups.length > maxGroups;
  return { groups: groups.slice(0, maxGroups), method: 'loaded', rows_scanned: rows.length, rows_capped: false, groups_truncated: truncated };
}

const NUMERIC = /^-?\d+(\.\d+)?(e[+-]?\d+)?$/i;
const collator = new Intl.Collator(undefined, { numeric: true });
const numberOf = (s: string) => (NUMERIC.test(s.trim()) ? Number(s.trim()) : null);
/** Header order: numbers (and numeric text) by value, then text, NULL last. */
function compareLabel(a: string | null, b: string | null): number {
  if (a === b) return 0;
  if (a === null) return 1;
  if (b === null) return -1;
  const x = numberOf(a);
  const y = numberOf(b);
  if (x !== null && y !== null) return x - y || collator.compare(a, b);
  if (x !== null) return -1;
  if (y !== null) return 1;
  return collator.compare(a, b);
}
/** Keys compared field by field, as the table orders its headers. */
export function compareKeys(a: (string | null)[], b: (string | null)[]): number {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    const c = compareLabel(a[i], b[i]);
    if (c) return c;
  }
  return a.length - b.length;
}

export interface PivotLabels { nul: string; others: string }
export interface PivotTable {
  /** Header labels, one per field; `[]` on a side without fields. The
   *  "Otros" column's is `[others, '', …]`. */
  rowKeys: string[][];
  colKeys: string[][];
  /** An "Otros" column last, and how many column values it holds. */
  others: boolean;
  folded: number;
  /** Key `r * colKeys.length + c`: one value per pivot value; absent: no rows there. */
  cells: Map<number, (number | null)[]>;
  rowTotals: (number | null)[][];
  colTotals: (number | null)[][];
  grand: (number | null)[];
  /** Per value, the lowest and highest cell (not the totals nor the
   *  "Otros" column); null: none. */
  ranges: ({ min: number; max: number } | null)[];
  /** The groups were cut: the last row read was dropped, and the totals
   *  cover only the rows shown. */
  cut: boolean;
  /** With a cut, how many groups were read (the cap that cut them: 100,000,
   *  or 10,000 on an older driver host); else 0. */
  cap: number;
  /** Groups were dropped anywhere (see `PivotData.groups_dropped`): the
   *  cells shown are right, others are missing. */
  dropped: boolean;
  /** Whether the totals are shown: never when groups were dropped (they
   *  would leave out values silently). */
  totals: boolean;
}

/** Merged measures (`values[i]` for measure `i`) and, from the client
 *  paths, how many numbers each one saw (`numbers`, summed). */
interface Merged { values: (number | null)[]; numbers: number[] | null }
function mergeInto(into: Merged, g: GroupStats, funcs: AggFn[]) {
  funcs.forEach((f, i) => {
    const v = g.values[i] ?? null;
    if (v === null) return;
    const cur = into.values[i];
    into.values[i] = cur === null ? v : f === 'min' ? Math.min(cur, v) : f === 'max' ? Math.max(cur, v) : cur + v;
  });
  if (into.numbers && g.numbers) g.numbers.forEach((k, i) => { into.numbers![i] += k; });
}
/** A pivot value from merged measures: an average divides its sum by how
 *  many numbers it saw (its count measure, when the groups carry no
 *  numbers). */
function reduce(m: Merged, slots: number[][]): (number | null)[] {
  return slots.map((s) => {
    if (s.length === 1) return m.values[s[0]];
    const sum = m.values[s[0]];
    const count = m.numbers ? m.numbers[s[1]] : m.values[s[1]];
    return sum === null || !count ? null : sum / count;
  });
}

/** The table for `s` over `data`'s groups (keys: `req.keys`). */
export function shapePivot(s: PivotSettings, req: PivotRequest, data: PivotData, L: PivotLabels): PivotTable {
  const nr = s.rows.length;
  const funcs = req.measures.map((m) => m.func);
  const rowOf = (g: GroupStats) => g.keys.slice(0, nr);
  const colOf = (g: GroupStats) => g.keys.slice(nr);
  const id = (k: (string | null)[]) => JSON.stringify(k);
  let groups = data.groups;
  const cut = data.groups_truncated;
  if (cut && groups.length) {
    // The last row read may be missing some of its columns: dropped, unless
    // it is the only one.
    const last = id(rowOf(groups[groups.length - 1]));
    if (groups.some((g) => id(rowOf(g)) !== last)) groups = groups.filter((g) => id(rowOf(g)) !== last);
  }
  const distinct = (pick: (g: GroupStats) => (string | null)[]) => {
    const seen = new Map<string, (string | null)[]>();
    for (const g of groups) { const k = pick(g); const i = id(k); if (!seen.has(i)) seen.set(i, k); }
    return [...seen.values()].sort(compareKeys);
  };
  const rows = distinct(rowOf);
  const allCols = distinct(colOf);
  const shown = allCols.slice(0, PIVOT_MAX_COLUMNS);
  const folded = allCols.length - shown.length;
  const label = (k: (string | null)[]) => k.map((v) => v ?? L.nul);
  const colKeys = shown.map(label);
  if (folded > 0) colKeys.push(s.columns.map((_, i) => (i ? '' : L.others)));
  const rowAt = new Map(rows.map((k, i) => [id(k), i]));
  const colAt = new Map(allCols.map((k, i) => [id(k), Math.min(i, PIVOT_MAX_COLUMNS)]));
  const nc = colKeys.length;
  const counted = groups.some((g) => !!g.numbers?.length);
  const blank = (): Merged => ({ values: funcs.map(() => null), numbers: counted ? funcs.map(() => 0) : null });
  const cellM = new Map<number, Merged>();
  const rowM = rows.map(blank);
  const colM = colKeys.map(blank);
  const grandM = blank();
  for (const g of groups) {
    const r = rowAt.get(id(rowOf(g)))!;
    const c = colAt.get(id(colOf(g)))!;
    const at = r * nc + c;
    let m = cellM.get(at);
    if (!m) { m = blank(); cellM.set(at, m); }
    mergeInto(m, g, funcs);
    mergeInto(rowM[r], g, funcs);
    mergeInto(colM[c], g, funcs);
    mergeInto(grandM, g, funcs);
  }
  const cells = new Map<number, (number | null)[]>();
  const ranges: ({ min: number; max: number } | null)[] = req.slots.map(() => null);
  const othersAt = folded > 0 ? nc - 1 : -1;
  for (const [at, m] of cellM) {
    const v = reduce(m, req.slots);
    cells.set(at, v);
    if (at % nc === othersAt) continue;
    v.forEach((x, i) => {
      if (x === null || !Number.isFinite(x)) return;
      const r = ranges[i];
      ranges[i] = r ? { min: Math.min(r.min, x), max: Math.max(r.max, x) } : { min: x, max: x };
    });
  }
  return {
    rowKeys: rows.map(label),
    colKeys,
    others: folded > 0,
    folded,
    cells,
    rowTotals: rowM.map((m) => reduce(m, req.slots)),
    colTotals: colM.map((m) => reduce(m, req.slots)),
    grand: reduce(grandM, req.slots),
    ranges,
    cut,
    cap: cut ? data.groups.length : 0,
    dropped: !!data.groups_dropped,
    totals: !data.groups_dropped,
  };
}

/** Where `v` sits in its value's range, 0 to 1 (0.5 when they're all the
 *  same); null without a value or a range. */
export function scaleShade(v: number | null, range: { min: number; max: number } | null): number | null {
  if (v === null || !range) return null;
  return range.min === range.max ? 0.5 : (v - range.min) / (range.max - range.min);
}

interface SheetLabels { total: string; value: (v: PivotValue) => string }
/** A column's header parts: its key (just "Otros" for that one), then the
 *  value's name when there are several values or no column fields. */
function columnName(t: PivotTable, c: number, s: PivotSettings, v: number, L: SheetLabels): string[] {
  const key = t.others && c === t.colKeys.length - 1 ? [t.colKeys[c][0]] : t.colKeys[c];
  return [...key, ...(s.values.length > 1 || !key.length ? [L.value(s.values[v])] : [])];
}

/** The table as rows to export, as it is shown: the row fields' labels,
 *  each column's values, the row totals (with column fields), and a total
 *  row (with row fields); no totals when groups were dropped. */
export function pivotSheet(t: PivotTable, s: PivotSettings, L: SheetLabels): { columns: ResultColumn[]; rows: Cell[][] } {
  const nv = s.values.length;
  const nc = t.colKeys.length;
  const totals = t.totals && s.columns.length > 0;
  const columns: ResultColumn[] = s.rows.map((name) => ({ name, type_name: 'text' }));
  for (let c = 0; c < nc; c++) {
    for (let v = 0; v < nv; v++) columns.push({ name: columnName(t, c, s, v, L).join(' · '), type_name: 'double' });
  }
  if (totals) {
    for (let v = 0; v < nv; v++) columns.push({ name: nv > 1 ? `${L.total} · ${L.value(s.values[v])}` : L.total, type_name: 'double' });
  }
  const rows: Cell[][] = t.rowKeys.map((key, r) => {
    const row: Cell[] = [...key];
    for (let c = 0; c < nc; c++) {
      const cell = t.cells.get(r * nc + c);
      for (let v = 0; v < nv; v++) row.push(cell?.[v] ?? null);
    }
    if (totals) row.push(...t.rowTotals[r]);
    return row;
  });
  if (t.totals && s.rows.length) {
    const row: Cell[] = s.rows.map((_, i) => (i ? null : L.total));
    for (let c = 0; c < nc; c++) row.push(...t.colTotals[c]);
    if (totals) row.push(...t.grand);
    rows.push(row);
  }
  return { columns, rows };
}

/** The header rows over the rendered columns (each column key's values,
 *  then the totals): one per column field, then the value names when there
 *  are several values or no column fields. A label equal to its left
 *  neighbour's under the same parents is ''. */
export function columnHeads(t: PivotTable, s: PivotSettings, L: SheetLabels): string[][] {
  const nv = s.values.length;
  const levels = s.columns.length;
  const names = nv > 1 || !levels;
  const raw: string[][] = Array.from({ length: levels + (names ? 1 : 0) }, () => []);
  const push = (key: string[], v: number) => {
    for (let i = 0; i < levels; i++) raw[i].push(key[i] ?? '');
    if (names) raw[levels].push(L.value(s.values[v]));
  };
  for (const key of t.colKeys) for (let v = 0; v < nv; v++) push(key, v);
  if (levels && t.totals) for (let v = 0; v < nv; v++) push([L.total], v);
  return raw.map((row, i) => row.map((label, j) => {
    if (!j || label !== row[j - 1]) return label;
    for (let k = 0; k < i; k++) if (raw[k][j] !== raw[k][j - 1]) return label;
    return '';
  }));
}

/** The items to render of `count` items of `size` px, scrolled to `offset`
 *  in a `viewport` px tall (or wide) box: `[from, to)`, with `overscan`
 *  more on each side. */
export function windowRange(offset: number, viewport: number, size: number, count: number, overscan = 4): { from: number; to: number } {
  const from = Math.max(0, Math.floor(offset / size) - overscan);
  const to = Math.min(count, Math.ceil((offset + viewport) / size) + overscan);
  return { from: Math.min(from, to), to };
}

/** Where the pivot's numbers come from:
 *  - 'loaded': the rows the pane has are the whole result;
 *  - 'whole': they're cut and their run can be read again (pivot_aggregate);
 *  - 'partial': they're cut and nothing can read the run again. */
export type PivotMode = 'loaded' | 'whole' | 'partial';
export function pivotMode(result: { rows: unknown[]; total_rows: number; truncated: boolean }, source: { notebookTab?: string } | null | undefined): PivotMode {
  const cut = result.truncated || result.total_rows > result.rows.length;
  if (!cut) return 'loaded';
  return source ? 'whole' : 'partial';
}
/** A DataFrame SQL cell's pivot runs on its own (local DuckDB); a
 *  connection's waits for "Calcular". */
export function pivotAutoRuns(source: { notebookTab?: string } | null | undefined): boolean {
  return !!source?.notebookTab;
}
