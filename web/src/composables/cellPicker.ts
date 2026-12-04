import type { Cell, LookupRow, ObjectRef } from '../api/types';
import type { ColumnDef, TableSchema } from '../api/schema-types';
import type { FkLink, GridLinks } from './fkJump';

// What the grid's cell editor offers under its input: the rows a foreign key
// can point to (key plus a text label, read with `lookup_rows`), or an
// enumerated column's values (several at once for a MySQL `SET`). Free
// typing always stays: the list only helps. The relations and the values
// come from the cached `database_schema` (fkJump's `relationsSchema`).

/** Rows the lookup reads at most (the driver clamps it too: `lookup::LOOKUP_MAX`). */
export const LOOKUP_LIMIT = 50;
/** Quiet time after typing before a server search. */
export const LOOKUP_DEBOUNCE_MS = 300;

export interface LookupHint {
  kind: 'lookup';
  /** The foreign key, seen from the result (`cols` are the result's columns). */
  link: FkLink;
  /** The referenced table's key columns, in key order. */
  keyColumns: string[];
  /** The referenced table's column shown and searched; null: none fits. */
  label: string | null;
  /** The engine bills metadata reads: the list loads once, a server search only on demand. */
  billed: boolean;
}
export interface EnumHint {
  kind: 'enum';
  values: string[];
  /** A `SET`: several values, comma-joined. */
  multi: boolean;
}
export type CellHint = LookupHint | EnumHint;

const TEXT_TYPES = new Set([
  'char', 'varchar', 'nchar', 'nvarchar', 'varchar2', 'nvarchar2', 'character', 'bpchar', 'citext', 'string', 'text',
  'tinytext', 'mediumtext', 'longtext', 'name', 'symbol', 'fixedstring',
]);
/** Dialects whose `text`/`ntext` are legacy large objects that can't be compared or sorted. */
const NO_TEXT_LABEL = new Set(['mssql', 'sybase']);

/** A text type the lookup can label and search with (case-insensitive leading word: char, varchar, nchar,
 *  nvarchar, varchar2, nvarchar2, character, bpchar, citext, string, text, tinytext, mediumtext, longtext,
 *  name, symbol, fixedstring, LowCardinality(String), Nullable(String)); never text/ntext on mssql/sybase. */
export function isLabelType(dataType: string, dialect: string): boolean {
  let ty = dataType.trim().toLowerCase();
  // ClickHouse's wrappers: the type inside is what counts.
  for (let m = /^(?:lowcardinality|nullable)\((.*)\)$/.exec(ty); m; m = /^(?:lowcardinality|nullable)\((.*)\)$/.exec(ty)) ty = m[1].trim();
  if (ty.endsWith('[]')) return false; // an array of text
  const word = /^[a-z_][a-z0-9_]*/.exec(ty)?.[0] ?? '';
  if (word === 'text' && NO_TEXT_LABEL.has(dialect)) return false;
  return TEXT_TYPES.has(word);
}

const same = (a: string, b: string) => a === b || a.toLowerCase() === b.toLowerCase();

/** The referenced table's column a lookup shows and searches: among its text columns that aren't in
 *  the key, the first that leads an index, else the first NOT NULL one, else the first one; else the
 *  key itself when it's a single text column; else none. */
export function labelColumn(parent: TableSchema, keyColumns: string[], dialect: string): string | null {
  const text = parent.columns.filter((c) => isLabelType(c.data_type, dialect));
  const others = text.filter((c) => !keyColumns.some((k) => same(k, c.name)));
  const leadsIndex = (c: ColumnDef) => parent.indexes.some((ix) => ix.columns.length > 0 && same(ix.columns[0], c.name));
  const pick = others.find(leadsIndex) ?? others.find((c) => !c.nullable) ?? others[0];
  if (pick) return pick.name;
  if (keyColumns.length === 1) return text.find((c) => same(c.name, keyColumns[0]))?.name ?? null;
  return null;
}

/** Per result column: a lookup for every column of a parent FK whose columns are all in the result
 *  (the first FK when a column is in several), else the enum values of the column it comes from. */
export function cellHints(a: {
  table: TableSchema | undefined; columns: string[]; source: (name: string) => string | null;
  links: GridLinks | null; parentOf: (link: FkLink) => TableSchema | undefined; dialect: string; billed: boolean;
}): Record<number, CellHint> {
  const out: Record<number, CellHint> = {};
  for (const link of a.links?.parents ?? []) {
    const parent = a.parentOf(link);
    const keyColumns = link.otherColumns;
    const hint: LookupHint = { kind: 'lookup', link, keyColumns, label: parent ? labelColumn(parent, keyColumns, a.dialect) : null, billed: a.billed };
    for (const c of link.cols) out[c] ??= hint;
  }
  if (!a.table) return out;
  const columns = a.table.columns;
  a.columns.forEach((name, i) => {
    if (out[i]) return;
    const base = a.source(name);
    if (base === null) return;
    const def = columns.find((c) => c.name === base) ?? columns.find((c) => same(c.name, base));
    if (!def?.enum_values?.length) return;
    out[i] = { kind: 'enum', values: def.enum_values, multi: def.data_type.trim().toLowerCase().startsWith('set(') };
  });
  return out;
}

/** The cells a picked row sets: each of the link's result columns with its key part. */
export function lookupFills(link: FkLink, key: Cell[]): [number, Cell][] {
  return link.cols.map((c, i) => [c, key[i] ?? null]);
}

/** A SET text's members that are values, in declared order. */
export function setSelected(text: string, values: string[]): string[] {
  const members = new Set(text.split(',').map((s) => s.trim()));
  return values.filter((v) => members.has(v));
}

/** The SET text with `value` switched on or off: comma-joined, in declared order. */
export function setToggle(text: string, value: string, values: string[]): string {
  const on = new Set(setSelected(text, values));
  if (on.has(value)) on.delete(value); else on.add(value);
  return values.filter((v) => on.has(v)).join(',');
}

/** The options whose label contains `text`, ignoring case; all of them for an empty text. */
export function filterOptions<T>(options: T[], text: string, label: (o: T) => string): T[] {
  const q = text.toLowerCase();
  return q ? options.filter((o) => label(o).toLowerCase().includes(q)) : options;
}

/** What a key does while the list shows: only ↓ enters it, ↑ from the first item leaves it; Enter
 *  picks (toggles in a SET) the highlighted item, or commits the typed text when none is. */
export function pickerKey(s: { highlight: number | null; count: number; multi: boolean }, key: string):
  { highlight: number | null; action: 'none' | 'pick' | 'toggle' | 'commit' | 'cancel' } {
  if (s.count <= 0) return { highlight: null, action: 'none' };
  const h = s.highlight === null ? null : Math.min(s.highlight, s.count - 1);
  switch (key) {
    case 'ArrowDown': return { highlight: h === null ? 0 : Math.min(h + 1, s.count - 1), action: 'none' };
    case 'ArrowUp': return { highlight: h === null || h === 0 ? null : h - 1, action: 'none' };
    case 'Enter': return h === null ? { highlight: null, action: 'commit' } : { highlight: h, action: s.multi ? 'toggle' : 'pick' };
    case 'Escape': return { highlight: null, action: 'cancel' };
    default: return { highlight: h, action: 'none' };
  }
}

/** How long a billed engine's first rows of a table are kept: as long as the structure (`relationsSchema`). */
export const LOOKUP_CACHE_MS = 5 * 60_000;

export interface RowsCache {
  /** `key`'s rows: the kept ones while fresh, else `read()`'s, kept unless it fails or answers null. */
  get(key: string, read: () => Promise<LookupRow[] | null>): Promise<LookupRow[] | null>;
}

/** A lookup's first rows per key, for `ttlMs`. */
export function createRowsCache(ttlMs = LOOKUP_CACHE_MS, now: () => number = () => Date.now()): RowsCache {
  const kept = new Map<string, { at: number; rows: Promise<LookupRow[] | null> }>();
  const forget = (key: string, rows: Promise<LookupRow[] | null>) => {
    if (kept.get(key)?.rows === rows) kept.delete(key);
  };
  return {
    get(key, read) {
      const hit = kept.get(key);
      if (hit && now() - hit.at < ttlMs) return hit.rows;
      const rows = read();
      kept.set(key, { at: now(), rows });
      rows.then((r) => { if (r === null) forget(key, rows); }, () => forget(key, rows));
      return rows;
    },
  };
}

/** What a lookup's first rows depend on: the connection, database, table, key and label. */
export function lookupCacheKey(connectionId: string, database: string, table: ObjectRef, keyColumns: string[], label: string | null): string {
  return JSON.stringify([connectionId, database, table.schema, table.name, keyColumns, label]);
}

/** A billed engine's first rows (BigQuery scans, and bills, every read): one read per table and label
 *  for the app's life within `LOOKUP_CACHE_MS`, not one per editor opened. */
export const billedFirstRows = createRowsCache();

/** Drivers whose collections declare enums only in a `$jsonSchema` validator (MongoDB's family). */
export const VALIDATOR_DRIVERS = new Set(['mongodb', 'ferretdb', 'documentdb']);

/** The enums of one collection from its definition (`get_definition`: its `listCollections` entry as
 *  JSON), as the driver's `database_schema` reads them: the validator's top-level properties whose
 *  `enum` holds strings only. Reading the whole database's structure would sample every collection.
 *  Null when the text isn't such a definition or declares no enum. */
export function validatorEnums(definition: string, target: ObjectRef): TableSchema | null {
  let spec: unknown;
  try {
    spec = JSON.parse(definition);
  } catch {
    return null;
  }
  const obj = (v: unknown): Record<string, unknown> | null =>
    v !== null && typeof v === 'object' && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  const props = obj(obj(obj(obj(obj(spec)?.options)?.validator)?.$jsonSchema)?.properties);
  if (!props) return null;
  const columns: ColumnDef[] = [];
  for (const [name, p] of Object.entries(props)) {
    const values = obj(p)?.enum;
    if (!Array.isArray(values) || !values.length || !values.every((v) => typeof v === 'string')) continue;
    columns.push({
      name, data_type: 'string', nullable: true, default_value: null, auto_increment: false, comment: null, options: {},
      enum_values: values as string[],
    });
  }
  if (!columns.length) return null;
  return {
    kind: target.kind, schema: target.schema, name: target.name, columns, primary_key: null, foreign_keys: [], indexes: [],
    comment: null, options: {},
  };
}

export interface LookupState {
  /** The text the state is for. */
  search: string;
  /** Its rows (the previous ones while a new search loads); null before any. */
  rows: LookupRow[] | null;
  loading: boolean;
  error: string | null;
  /** The engine (or its driver host) has no lookup: no list. */
  unsupported: boolean;
}
export interface LookupSearch {
  /** The typed text changed: search it after the quiet time (never on a billed engine). */
  type(text: string): void;
  /** Search it at once (the list opening; a billed engine's "Buscar en el servidor"). */
  now(text: string): void;
  /** The editor closed: no more reads, late replies dropped. */
  dispose(): void;
}

const errorText = (e: unknown) => {
  const m = (e as { message?: unknown } | null)?.message;
  return typeof m === 'string' ? m : String(e);
};

/** `type`: after debounceMs of quiet (never when billed); `now`: at once. One answer kept per text;
 *  a reply for a text that is no longer the latest updates the cache only. fetch → null = unsupported. */
export function createLookupSearch(fetch: (search: string) => Promise<LookupRow[] | null>,
  onState: (s: LookupState) => void, opts: { debounceMs?: number; billed?: boolean } = {}): LookupSearch {
  const debounceMs = opts.debounceMs ?? LOOKUP_DEBOUNCE_MS;
  const cache = new Map<string, LookupRow[]>();
  const inFlight = new Set<string>();
  let state: LookupState = { search: '', rows: null, loading: false, error: null, unsupported: false };
  let latest: string | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let closed = false;

  const emit = (s: Partial<LookupState>) => {
    state = { ...state, ...s };
    onState(state);
  };
  const stopTimer = () => {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  };
  /** Shows `text`'s answer when it's known, else reads it (once at a time per text). */
  const run = (text: string) => {
    latest = text;
    const hit = cache.get(text);
    if (hit) { emit({ search: text, rows: hit, loading: false, error: null }); return; }
    emit({ search: text, loading: true, error: null });
    if (inFlight.has(text)) return;
    inFlight.add(text);
    fetch(text).then(
      (rows) => {
        inFlight.delete(text);
        if (closed) return;
        if (rows === null) { emit({ loading: false, unsupported: true }); return; }
        cache.set(text, rows);
        if (latest === text) emit({ search: text, rows, loading: false, error: null });
      },
      (e) => {
        inFlight.delete(text);
        if (!closed && latest === text) emit({ search: text, rows: null, loading: false, error: errorText(e) });
      },
    );
  };

  return {
    type(text) {
      if (closed || state.unsupported || opts.billed) return;
      stopTimer();
      latest = text;
      if (cache.has(text)) { run(text); return; }
      emit({ search: text, loading: true, error: null });
      timer = setTimeout(() => { timer = null; run(text); }, debounceMs);
    },
    now(text) {
      if (closed || state.unsupported) return;
      stopTimer();
      run(text);
    },
    dispose() {
      closed = true;
      stopTimer();
    },
  };
}
