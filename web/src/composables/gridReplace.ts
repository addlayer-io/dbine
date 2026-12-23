// Find and replace in a result's grid (the Replace row of the search bar,
// gridSearch.ts): which cells a replacement may change, what it makes of
// each one, the pass over a whole result in slices, and how the new values
// become pending edits (the same ones a cell typed by hand makes: nothing is
// written until the grid's "Guardar").
//
// - Only text is replaced: a column whose type holds text (or a typeless
//   column's string cells, as document engines give them). Other types,
//   NULL, binary values (`0x…`), values the grid has only part of (a cut
//   long text) and the columns the grid doesn't edit are skipped and
//   counted, each with its reason.
// - A replacement that would make the value invalid for its column (a UUID
//   that's no longer one, JSON or XML that no longer parses, a value
//   outside an ENUM's list, a text longer than a `varchar(n)`) isn't
//   applied either.
// - The substitutions are JavaScript's: with "Expresión regular", `$1`…`$n`,
//   `$<name>`, `$&` and `$$` in the replacement; without it, the
//   replacement is taken as it is.

import type { Cell, ResultColumn } from '../api/types';
import { editsInline, isBinaryType, isTextType, looksBinary } from './cellValue';
import { cellText, yieldNow, type EditsByRow } from './gridSearch';
import { vectorMeta } from './vector';

/** Where "Reemplazar todo" looks: every searched column, the column of the
 *  active cell, or the selected cells. */
export type ReplaceScope = 'all' | 'column' | 'selection';

/** Why a matching cell is left as it is. */
export type SkipReason = 'type' | 'null' | 'binary' | 'cut' | 'readOnly' | 'invalid' | 'deleted';
/** In the order the count lists them. */
export const SKIP_REASONS: SkipReason[] = ['type', 'null', 'binary', 'cut', 'readOnly', 'invalid', 'deleted'];

/** What a column's cells are to a replacement. */
export type ColumnPlan =
  | {
    kind: 'text';
    /** What the new value must still be. */
    check: 'plain' | 'uuid' | 'json' | 'xml';
    /** Characters at most (`varchar(20)`), or bytes for `FixedString(n)`. */
    max: number | null;
    bytes: boolean;
    /** An ENUM's (or SET's) values, when known. */
    values: string[] | null;
    multi: boolean;
    /** No type: only string cells are text; JSON documents stay JSON. */
    typeless: boolean;
  }
  | { kind: 'skip'; reason: SkipReason };

/** Types made of other values (arrays, maps, rows…): their text is how the
 *  grid writes them, not a text value. */
const COMPOSITE = /array|\[\]$|^_|^(map|tuple|nested|struct|row|list|record|multiset|set)\s*[(<]/i;
/** Types whose `(n)` is a length: the fixed and variable character types. */
const LENGTHED = /char|fixedstring|^string\s*\(/i;
const UUID = /^\{?[0-9a-f]{8}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{4}-?[0-9a-f]{12}\}?$/i;

/** How a replacement treats column `col`. `readOnly`: the grid doesn't edit
 *  it; `values`: its ENUM / SET values, when the pane knows them. */
export function columnPlan(col: ResultColumn, opts: { readOnly?: boolean; values?: string[] | null; multi?: boolean } = {}): ColumnPlan {
  if (opts.readOnly) return { kind: 'skip', reason: 'readOnly' };
  if (vectorMeta(col)) return { kind: 'skip', reason: 'type' };
  const ty = (col.type_name ?? '').trim();
  if (ty && isBinaryType(ty)) return { kind: 'skip', reason: 'binary' };
  const base = { kind: 'text' as const, max: null, bytes: false, values: opts.values ?? null, multi: !!opts.multi };
  if (!ty) return { ...base, check: 'plain', typeless: true };
  if (COMPOSITE.test(ty) || !isTextType(ty)) return { kind: 'skip', reason: 'type' };
  const low = ty.toLowerCase();
  const check = /uuid|uniqueidentifier/.test(low) ? 'uuid' : /json/.test(low) ? 'json' : /xml/.test(low) ? 'xml' : 'plain';
  const n = LENGTHED.test(low) && !/text|clob/.test(low) ? /\(\s*(\d+)\s*(?:char|byte)?\s*\)/i.exec(ty)?.[1] : undefined;
  return { ...base, check, max: n ? Number(n) : null, bytes: /fixedstring/.test(low), typeless: false };
}

/** A typeless cell that holds a JSON document (or array): a document
 *  engine's nested field. */
function isJsonDocument(v: string): boolean {
  const t = v.trimStart()[0];
  if (t !== '{' && t !== '[') return false;
  try { JSON.parse(v); return true; } catch { return false; }
}

/** XML that parses: the value may be a fragment (several elements, text).
 *  Without a parser (the tests) anything goes; the server still checks. */
function wellFormedXml(s: string): boolean {
  const P = (globalThis as { DOMParser?: typeof DOMParser }).DOMParser;
  if (!P) return true;
  const body = s.replace(/^\s*<\?xml[^>]*\?>/i, '');
  const doc = new P().parseFromString(`<dbine-root>${body}</dbine-root>`, 'application/xml');
  return doc.getElementsByTagName('parsererror').length === 0;
}

const encoder = new TextEncoder();

/** The new value is still one of its column. */
export function validFor(s: string, plan: ColumnPlan, json = false): boolean {
  if (plan.kind !== 'text') return false;
  if (plan.max !== null) {
    const len = plan.bytes ? encoder.encode(s).length : [...s].length;
    if (len > plan.max) return false;
  }
  if (plan.check === 'uuid' && !UUID.test(s.trim())) return false;
  if (plan.check === 'json' || json) {
    try { JSON.parse(s); } catch { return false; }
  }
  if (plan.check === 'xml' && !wellFormedXml(s)) return false;
  if (plan.values) {
    const parts = plan.multi ? (s === '' ? [] : s.split(',')) : [s];
    if (!parts.every((p) => plan.values!.includes(p))) return false;
  }
  return true;
}

/** What to replace and with what: `find` tests a cell (gridSearch's
 *  `compileSearch`), `replacement` is the text typed. */
export interface Replacer {
  find: RegExp;
  /** `find` with the `g` flag: every match in the cell is replaced. */
  all: RegExp;
  replacement: string;
  /** `$1`, `$&`… are substitutions (a regular expression search). */
  regex: boolean;
}

export function replacer(find: RegExp, replacement: string, regex: boolean): Replacer {
  const all = new RegExp(find.source, find.flags.includes('g') ? find.flags : find.flags + 'g');
  return { find, all, replacement, regex };
}

/** `text` with every match replaced. */
export function replaceText(text: string, r: Replacer): string {
  r.all.lastIndex = 0;
  return r.regex ? text.replace(r.all, r.replacement) : text.replace(r.all, () => r.replacement);
}

/** What a replacement does to one cell: nothing (null: no match), its new
 *  text, or why it's left as it is. `v` is the value the grid shows (a
 *  pending edit, if any); `typeName` its column's type. */
export function replaceCell(v: Cell | undefined, plan: ColumnPlan, r: Replacer, typeName: string): { value: string } | { skip: SkipReason } | null {
  if (v === null || v === undefined) return r.find.test('') ? { skip: 'null' } : null;
  const text = cellText(v)!;
  if (!r.find.test(text)) return null;
  if (plan.kind === 'skip') return { skip: plan.reason };
  if (typeof v !== 'string') return { skip: 'type' };
  if (looksBinary(v, typeName)) return { skip: 'binary' };
  if (!editsInline(v, typeName)) return { skip: 'cut' };
  const json = plan.typeless && isJsonDocument(v);
  const next = replaceText(text, r);
  if (next !== text && !validFor(next, plan, json)) return { skip: 'invalid' };
  return { value: next };
}

/** A block of cells to go over: rows `from`..`to` (inclusive) of what the
 *  grid shows, `rowAt` mapping them to the result's rows (the "Solo filas"
 *  filter; absent: the same), in columns `cols`. */
export interface Area {
  from: number;
  to: number;
  cols: number[];
  rowAt?: (p: number) => number;
}

/** A replacement's pass over a result. */
export interface ReplacePass {
  /** The result's rows (new rows aren't searched, so never replaced). */
  rows: Cell[][];
  /** The pending edits by row: cells are read as the grid shows them. */
  edits: EditsByRow;
  /** Rows marked for deletion. */
  deleted: Set<number>;
  /** Per column (`columnPlan`). */
  plans: ColumnPlan[];
  types: string[];
  replacer: Replacer;
  areas: Area[];
  /** The cell holds bytes the user loaded as such. */
  isBytes?: (r: number, c: number) => boolean;
}

/** What a pass found: the matching cells, those it changes, the rows they
 *  are in and the matching cells it leaves, by reason. */
export interface ReplaceTally {
  matched: number;
  changed: number;
  rows: number;
  skipped: Partial<Record<SkipReason, number>>;
}

export interface Change {
  r: number;
  c: number;
  value: string;
}

/** Cells to go over in `areas` (for the progress). */
export function areaSize(areas: Area[]): number {
  return areas.reduce((n, a) => n + Math.max(0, a.to - a.from + 1) * a.cols.length, 0);
}

/**
 * Goes over every cell of the pass's areas in slices of about `sliceMs`,
 * yielding between them so the window keeps responding; `onProgress` gets
 * the cells gone over and their total. Returns the tally and, with
 * `collect`, the changes; null when `cancelled()` said so.
 */
export async function runReplace(
  p: ReplacePass,
  opts: { collect: boolean; cancelled?: () => boolean; onProgress?: (done: number, total: number) => void; sliceMs?: number },
): Promise<{ tally: ReplaceTally; changes: Change[] } | null> {
  const tally: ReplaceTally = { matched: 0, changed: 0, rows: 0, skipped: {} };
  const changes: Change[] = [];
  const total = areaSize(p.areas);
  const budget = opts.sliceMs ?? 12;
  // Overlapping blocks of a selection: each cell once.
  const seen = p.areas.length > 1 ? new Set<number>() : null;
  const width = p.plans.length || 1;
  let done = 0;
  let lastRow = -1;
  let t0 = performance.now();
  const skip = (why: SkipReason) => { tally.skipped[why] = (tally.skipped[why] ?? 0) + 1; };
  for (const a of p.areas) {
    for (let q = a.from; q <= a.to; q++) {
      const r = a.rowAt ? a.rowAt(q) : q;
      const row = p.rows[r];
      done += a.cols.length;
      if (row) {
        const edit = p.edits[r];
        for (const c of a.cols) {
          if (seen) {
            const k = r * width + c;
            if (seen.has(k)) continue;
            seen.add(k);
          }
          const v = edit && c in edit ? edit[c] : row[c];
          const out = replaceCell(v, p.plans[c] ?? { kind: 'skip', reason: 'type' }, p.replacer, p.types[c] ?? '');
          if (!out) continue;
          tally.matched++;
          if ('skip' in out) { skip(out.skip); continue; }
          if (p.deleted.has(r)) { skip('deleted'); continue; }
          if (p.isBytes?.(r, c)) { skip('binary'); continue; }
          if (out.value === v) continue;
          tally.changed++;
          if (r !== lastRow) { tally.rows++; lastRow = r; }
          if (opts.collect) changes.push({ r, c, value: out.value });
        }
      }
      if (performance.now() - t0 >= budget) {
        opts.onProgress?.(done, total);
        await yieldNow();
        if (opts.cancelled?.()) return null;
        t0 = performance.now();
      }
    }
  }
  opts.onProgress?.(total, total);
  return { tally, changes };
}

/** A cell as it was before a replacement wrote it: its pending edit (`had`,
 *  `prev`), and what the replacement left there (`wrote`; undefined: no edit,
 *  the cell went back to its original value). */
export interface UndoEntry {
  r: number;
  c: number;
  had: boolean;
  prev: Cell;
  wrote: Cell | undefined;
}

function same(a: Cell, b: Cell) {
  return a === b || (a !== null && b !== null && String(a) === String(b) && typeof a === typeof b);
}

/** The changes as pending edits, written into `edits` (each row's edit
 *  object is kept: what's bound to it, like a cell loaded as bytes, stays).
 *  A value equal to the original drops the cell's edit, as typing the
 *  original back does. Returns how to undo it. */
export function applyChanges(edits: EditsByRow, rows: Cell[][], changes: Change[]): UndoEntry[] {
  const undo: UndoEntry[] = [];
  for (const ch of changes) {
    const row = edits[ch.r];
    const had = !!row && ch.c in row;
    const prev = had ? row![ch.c] : null;
    const original = rows[ch.r]?.[ch.c] ?? null;
    if (same(ch.value, original)) {
      if (row) {
        delete row[ch.c];
        if (!Object.keys(row).length) delete edits[ch.r];
      }
      undo.push({ r: ch.r, c: ch.c, had, prev, wrote: undefined });
    } else {
      (edits[ch.r] ??= {})[ch.c] = ch.value;
      undo.push({ r: ch.r, c: ch.c, had, prev, wrote: ch.value });
    }
  }
  return undo;
}

/** Puts back what `applyChanges` replaced, in `edits`, for the cells still
 *  as it left them (one edited since keeps that edit). Returns how many. */
export function undoChanges(edits: EditsByRow, undo: UndoEntry[]): number {
  let n = 0;
  for (let k = undo.length - 1; k >= 0; k--) {
    const u = undo[k];
    const row = edits[u.r];
    const now = row && u.c in row ? row[u.c] : undefined;
    if (now !== u.wrote) continue;
    if (u.had) (edits[u.r] ??= {})[u.c] = u.prev;
    else if (row) {
      delete row[u.c];
      if (!Object.keys(row).length) delete edits[u.r];
    }
    n++;
  }
  return n;
}

/**
 * Where rows `indexes` of `before` are in `after`, the same result read
 * again (whole): by their key (`keyOf`), so a pending edit stays on its row
 * whatever order the second read came in. Rows at the same place with the
 * same key keep it; a key read twice goes to its first unused place. A row
 * that's gone (deleted meanwhile) is left out.
 */
export function remapRows(before: Cell[][], after: Cell[][], indexes: number[], keyOf: (row: Cell[]) => string): Map<number, number> {
  const out = new Map<number, number>();
  const used = new Set<number>();
  let byKey: Map<string, number[]> | null = null;
  const pending: number[] = [];
  for (const i of indexes) {
    const old = before[i];
    if (!old) continue;
    if (after[i] && keyOf(after[i]) === keyOf(old)) {
      out.set(i, i);
      used.add(i);
    } else pending.push(i);
  }
  for (const i of pending) {
    if (!byKey) {
      byKey = new Map();
      after.forEach((row, k) => {
        const key = keyOf(row);
        const list = byKey!.get(key);
        if (list) list.push(k); else byKey!.set(key, [k]);
      });
    }
    const list = byKey.get(keyOf(before[i])) ?? [];
    const k = list.find((x) => !used.has(x));
    if (k === undefined) continue;
    out.set(i, k);
    used.add(k);
  }
  return out;
}
