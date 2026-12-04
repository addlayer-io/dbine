// A pivot table's settings by column NAME (not position), so they survive a
// re-run that reorders or adds columns: the row fields, the column fields,
// the values (an aggregate over a column, or the row count) and the colour
// scale. A notebook cell keeps them in `cell.chart.pivot` (never the
// numbers); PivotView applies them.

import type { AggFn, Measure } from '../api/types';

/** One value of the pivot: `func` over `column`; `column` null counts rows
 *  (only with 'count'). */
export type PivotValue = Measure;
export interface PivotSettings {
  rows: string[];
  columns: string[];
  values: PivotValue[];
  /** Colour each cell by its value (per value, lowest to highest). */
  scale: boolean;
}

/** Most fields between rows and columns (`aggregate::MAX_KEYS`). */
export const PIVOT_MAX_FIELDS = 8;
/** Most values (each average takes two measures: at most 16, `MAX_MEASURES`). */
export const PIVOT_MAX_VALUES = 8;
const FUNCS: readonly AggFn[] = ['count', 'sum', 'avg', 'min', 'max'];
const COUNT_ROWS: PivotValue = { column: null, func: 'count' };

/** The defaults for a result: the first non-numeric column as the rows,
 *  counting rows. `numeric`: the numeric columns' indices. */
export function defaultPivot(names: string[], numeric: number[]): PivotSettings {
  const text = names.findIndex((_, i) => !numeric.includes(i));
  return { rows: text < 0 ? [] : [names[text]], columns: [], values: [{ ...COUNT_ROWS }], scale: false };
}

/** The settings against a result's columns: fields and values over columns
 *  it lacks are left out; with no value left, counting rows. */
export function resolvePivot(s: PivotSettings, names: string[]): PivotSettings {
  const has = (n: string) => names.includes(n);
  const rows = s.rows.filter(has);
  const columns = s.columns.filter((c) => has(c) && !rows.includes(c));
  const values = s.values.filter((v) => v.column === null || has(v.column));
  return { rows, columns, values: values.length ? values : [{ ...COUNT_ROWS }], scale: s.scale };
}

const names = (v: unknown): string[] =>
  Array.isArray(v) ? [...new Set(v.filter((n): n is string => typeof n === 'string' && n !== ''))] : [];

function readValue(v: unknown): PivotValue | null {
  if (!v || typeof v !== 'object') return null;
  const o = v as Record<string, unknown>;
  const func = FUNCS.find((f) => f === o.func);
  if (!func) return null;
  if (o.column === null || o.column === undefined) return func === 'count' ? { column: null, func } : null;
  return typeof o.column === 'string' && o.column !== '' ? { column: o.column, func } : null;
}

/** Settings from stored JSON (a notebook file): what is valid and within
 *  the limits; null when no value is left. */
export function readPivotSettings(v: unknown): PivotSettings | null {
  if (!v || typeof v !== 'object') return null;
  const o = v as Record<string, unknown>;
  const rows = names(o.rows).slice(0, PIVOT_MAX_FIELDS);
  const columns = names(o.columns).filter((c) => !rows.includes(c)).slice(0, PIVOT_MAX_FIELDS - rows.length);
  const values = (Array.isArray(o.values) ? o.values : [])
    .map(readValue)
    .filter((x): x is PivotValue => x !== null)
    .slice(0, PIVOT_MAX_VALUES);
  if (!values.length) return null;
  return { rows, columns, values, scale: o.scale === true };
}

/** The settings as stored JSON. */
export function writePivotSettings(s: PivotSettings): Record<string, unknown> {
  return {
    rows: [...s.rows],
    columns: [...s.columns],
    values: s.values.map((v) => ({ column: v.column, func: v.func })),
    scale: s.scale,
  };
}
