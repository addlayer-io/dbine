import type { ObjectRef, ValueHit, ValueKind, ValueMatch, ValueSearchArgs } from '../api/types';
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

/** The grid filters a click opens the table with; null: open the object as
 *  is (a key). In order of preference:
 *  1. the whole value, by equality, for text, number and UUID columns;
 *  2. the row's primary key;
 *  3. the searched text with the search's mode (JSON: always contains). */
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
  const op = hit.kind === 'json' || form.mode === 'contains' ? 'contains' : form.mode === 'exact' ? 'eq' : 'starts_with';
  return [{ column: hit.column, op, values: [form.value.trim()] }];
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
