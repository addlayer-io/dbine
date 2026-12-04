import type { ObjectRef, SkippedTable, ValueHit, ValueKind, ValueMatch, ValueSearchArgs } from '../api/types';
import type { ColumnFilter } from './gridFilter';

// "Buscar en la base › Datos" (docs/search.md): the form, the args of
// `search_values`, the hits grouped by table, the grid filters a click opens
// the table with, and the value marked in each hit. Pure (only `import
// type`), so node:test loads it: valueSearch.test.mjs.

export interface ValueForm {
  value: string;
  mode: ValueMatch;
  caseSensitive: boolean;
  /** Empty: every schema. */
  schemas: string[];
  /** Text the table's name contains; empty: every table. */
  tableFilter: string;
  kinds: ValueKind[];
  maxPerTable: number;
  timeLimitS: number;
  /** Engines with key search: the keys to look at. */
  keyPattern: string;
}

export const ALL_KINDS: readonly ValueKind[] = ['text', 'number', 'date', 'uuid', 'json'];

/** Contains, ignoring case, every kind of column, 100 values and 30 seconds
 *  per table. Copy it (`kinds` is an array) before binding it to a form. */
export const DEFAULT_FORM: ValueForm = {
  value: '',
  mode: 'contains',
  caseSensitive: false,
  schemas: [],
  tableFilter: '',
  kinds: [...ALL_KINDS],
  maxPerTable: 100,
  timeLimitS: 30,
  keyPattern: '',
};

/** 0, NaN or nothing: `fallback`; else rounded into `lo..=hi`. */
function clamp(n: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(n) || n === 0) return fallback;
  return Math.min(hi, Math.max(lo, Math.round(n)));
}

export function searchArgs(form: ValueForm, connectionId: string, database: string, searchId: string): ValueSearchArgs {
  return {
    connection_id: connectionId,
    database,
    search_id: searchId,
    value: form.value.trim(),
    mode: form.mode,
    case_sensitive: form.caseSensitive,
    schemas: [...form.schemas],
    table_filter: form.tableFilter.trim(),
    kinds: [...form.kinds],
    max_per_table: clamp(form.maxPerTable, 1, 1000, DEFAULT_FORM.maxPerTable),
    table_time_limit_s: clamp(form.timeLimitS, 1, 600, DEFAULT_FORM.timeLimitS),
    key_pattern: form.keyPattern.trim(),
  };
}

export interface HitGroup {
  key: string;
  table: ObjectRef;
  hits: ValueHit[];
  /** The table reached the per-table maximum: it may hold more. */
  capped: boolean;
}

const tableKey = (t: ObjectRef) => `${t.kind}|${t.schema ?? ''}|${t.name}`;

/** Hits by table, tables in the order they were found. */
export function groupHits(hits: ValueHit[], capped: ObjectRef[]): HitGroup[] {
  const cappedKeys = new Set(capped.map(tableKey));
  const out = new Map<string, HitGroup>();
  for (const h of hits) {
    const key = tableKey(h.table);
    let g = out.get(key);
    if (!g) out.set(key, (g = { key, table: h.table, hits: [], capped: cappedKeys.has(key) }));
    g.hits.push(h);
  }
  return [...out.values()];
}

/** The hit's value as a number for an equality filter, or null when
 *  JavaScript can't hold it exactly (a 64-bit id past 2^53, a long decimal):
 *  rounded, it would find another row. */
function exactNumber(text: string): number | null {
  const s = text.trim();
  const n = Number(s);
  if (s === '' || !Number.isFinite(n)) return null;
  if (/^[+-]?\d+$/.test(s)) return Number.isSafeInteger(n) ? n : null;
  // A decimal: exact when its digits fit a double's 15 significant ones.
  const digits = s.replace(/^[+-]/, '').replace(/e[+-]?\d+$/i, '').replace('.', '').replace(/^0+/, '');
  return digits.length <= 15 ? n : null;
}

const pad = (n: number, w = 2) => String(n).padStart(w, '0');

/** The range a searched date covers, as the backend's `date_range`: a day
 *  (`YYYY-MM-DD`), a minute (`HH:MM`) or a second (`HH:MM:SS[.fff]`), the
 *  upper bound exclusive; written as the grid's filters take them. null:
 *  the value isn't a date. */
export function dateRange(value: string): [string, string] | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?)?$/.exec(value.trim());
  if (!m) return null;
  const [y, mo, d, h, mi, sec] = m.slice(1).map((p) => (p === undefined ? undefined : Number(p)));
  const start = new Date(Date.UTC(y!, mo! - 1, d!, h ?? 0, mi ?? 0, sec ?? 0));
  // A day that doesn't exist (2023-02-29) moves on: not a date.
  if (start.getUTCMonth() !== mo! - 1 || start.getUTCDate() !== d!) return null;
  const day = (t: Date) => `${pad(t.getUTCFullYear(), 4)}-${pad(t.getUTCMonth() + 1)}-${pad(t.getUTCDate())}`;
  const time = (t: Date) => `${day(t)} ${pad(t.getUTCHours())}:${pad(t.getUTCMinutes())}:${pad(t.getUTCSeconds())}`;
  if (h === undefined) {
    const next = new Date(start);
    next.setUTCDate(next.getUTCDate() + 1);
    return [day(start), day(next)];
  }
  const next = new Date(start.getTime() + (sec === undefined ? 60_000 : 1000));
  return [time(start), time(next)];
}

/** The grid filters a click opens the table with; null: open the object as
 *  is (a key). In order of preference:
 *  1. the whole value, by equality, for text, number and UUID columns;
 *  2. the row's primary key;
 *  3. a date: the searched day, minute or second (the cell may be any
 *     instant in it);
 *  4. the searched text with the search's mode (JSON: always contains). */
export function hitFilters(hit: ValueHit, form: Pick<ValueForm, 'value' | 'mode'>): ColumnFilter[] | null {
  if (hit.column === '') return null;
  if (hit.whole && (hit.kind === 'text' || hit.kind === 'uuid')) return [{ column: hit.column, op: 'eq', values: [hit.value] }];
  if (hit.whole && hit.kind === 'number') {
    const n = exactNumber(hit.value);
    if (n !== null) return [{ column: hit.column, op: 'eq', values: [n] }];
  }
  if (hit.key.length) return hit.key.map((k) => ({ column: k.column, op: 'eq', values: [k.value] }));
  // A number JavaScript can't hold: its text, as the engine shows it.
  if (hit.whole && hit.kind === 'number') return [{ column: hit.column, op: 'eq', values: [hit.value] }];
  const range = hit.kind === 'date' ? dateRange(form.value) : null;
  if (range) return [{ column: hit.column, op: 'ge', values: [range[0]] }, { column: hit.column, op: 'lt', values: [range[1]] }];
  const op = hit.kind === 'json' || form.mode === 'contains' ? 'contains' : form.mode === 'exact' ? 'eq' : 'starts_with';
  return [{ column: hit.column, op, values: [form.value.trim()] }];
}

/** What the status line adds after the count, as i18n keys: a key-value
 *  search stopped early (its hits are per key, so no `100+` shows it), a
 *  cancel, the 10,000-value cut, skipped tables. */
export function statusNotes(
  r: { cancelled: boolean; truncated: boolean; skipped: SkippedTable[] | unknown[]; capped: ObjectRef[] },
  keySearch: boolean,
): string[] {
  const out: string[] = [];
  if (keySearch && r.capped.length) out.push('search:keysCapped');
  if (r.cancelled) out.push('search:cancelled');
  if (r.truncated) out.push('search:valuesTruncated');
  if (r.skipped.length) out.push('search:skipped');
  return out;
}

/** Runs the steps before a search (connecting, the production notice) in
 *  order; false when one says no or the panel closed meanwhile (`alive`). */
export async function readyToSearch(checks: Array<() => Promise<boolean>>, alive: () => boolean): Promise<boolean> {
  for (const check of checks) {
    if (!(await check()) || !alive()) return false;
  }
  return alive();
}

/** Attaches the progress listener (`attach`), then runs the search,
 *  unless it was cancelled or its tab closed meanwhile (`wanted`): the
 *  backend registers a search only when it starts, so a `cancel_query`
 *  sent while the listener attached reaches nothing. Then nothing runs and
 *  `null` comes back. */
export async function startSearch<T>(attach: () => Promise<void>, run: () => Promise<T>, wanted: () => boolean): Promise<T | null> {
  await attach();
  if (!wanted()) return null;
  return run();
}

const escapeHtml = (s: string) => s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
const escapeRegExp = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

/** `text` HTML-escaped, with the searched value in <mark>: the whole text
 *  when it is the value (exact), the prefix (starts with), every occurrence
 *  (contains). */
export function markValue(text: string, form: Pick<ValueForm, 'value' | 'mode' | 'caseSensitive'>): string {
  const q = form.value.trim();
  if (!q) return escapeHtml(text);
  const body = escapeRegExp(q);
  const source = form.mode === 'exact' ? `^${body}$` : form.mode === 'starts_with' ? `^${body}` : body;
  let out = '';
  let last = 0;
  for (const m of text.matchAll(new RegExp(source, form.caseSensitive ? 'g' : 'gi'))) {
    out += `${escapeHtml(text.slice(last, m.index))}<mark>${escapeHtml(m[0])}</mark>`;
    last = m.index + m[0].length;
  }
  return out + escapeHtml(text.slice(last));
}
