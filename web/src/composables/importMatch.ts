// The import dialog's "rows that already exist" choice (ImportDialog.vue):
// the keys a target table offers to match rows by, the default one, and what
// stops the import before it starts. Backend: `import_file`'s `existing` and
// `key` (src-tauri/src/commands/import_match.rs).

/** What to do with the rows whose key the table already has. */
export type ExistingRows = 'insert' | 'update' | 'upsert' | 'insert_new';

export const EXISTING_ROWS: ExistingRows[] = ['insert', 'update', 'upsert', 'insert_new'];

/** The parts of a table's structure (`TableSchema`) the choice reads. */
export interface KeyedTable {
  columns: string[];
  primary_key?: { name: string | null; columns: string[] } | null;
  indexes?: { name: string; columns: string[]; unique: boolean; filter?: string | null }[];
}

/** A key the rows can be matched by. */
export interface KeyOption {
  /** `pk`, `unique:<index name>`, or `custom` (columns the user picks). */
  id: string;
  kind: 'pk' | 'unique' | 'custom';
  /** The index's name, for a unique key. */
  name: string | null;
  columns: string[];
}

export const CUSTOM_KEY = 'custom';

/**
 * The table's keys: its primary key, then each unique index or constraint
 * (a partial one, with a filter, isn't a key for every row: left out; one
 * with the primary key's columns too), then "columns I pick".
 */
export function keyOptions(table: KeyedTable | null): KeyOption[] {
  if (!table) return [];
  const out: KeyOption[] = [];
  const same = (a: string[], b: string[]) => a.length === b.length && a.every((c, i) => c.toLowerCase() === b[i]?.toLowerCase());
  const pk = table.primary_key?.columns ?? [];
  if (pk.length) out.push({ id: 'pk', kind: 'pk', name: table.primary_key?.name ?? null, columns: [...pk] });
  for (const ix of table.indexes ?? []) {
    if (!ix.unique || ix.filter || !ix.columns.length) continue;
    if (out.some((k) => same(k.columns, ix.columns))) continue;
    out.push({ id: `unique:${ix.name}`, kind: 'unique', name: ix.name, columns: [...ix.columns] });
  }
  return out;
}

/** A driver's `capabilities.append_only` (schema-types.ts). */
export type AppendOnlyCap = 'no' | 'all' | 'except_tables' | undefined;

/**
 * Whether an object of `kind` only takes new rows on this engine (its rows
 * can't be changed in place): then update and upsert aren't offered, so an
 * import never stops halfway at the first row to update.
 */
export function appendOnly(cap: AppendOnlyCap, kind: string | null | undefined): boolean {
  if (cap === 'all') return true;
  if (cap === 'except_tables') return (kind || 'table') !== 'table';
  return false;
}

/** Why a choice can't be picked for this table (an i18n key), or `null` when it can. */
export function modeUnavailable(mode: ExistingRows, tableHasKey: boolean, onlyNewRows: boolean): string | null {
  if (mode === 'insert') return null;
  if (!tableHasKey) return 'importData:existing.errors.noKey';
  if (onlyNewRows && (mode === 'update' || mode === 'upsert')) return 'importData:existing.errors.appendOnly';
  return null;
}

/** Whether the table has a key to match by (choices other than `insert` need one). */
export function hasKey(table: KeyedTable | null): boolean {
  return keyOptions(table).length > 0;
}

/** The key chosen by default: the primary key, else the first unique key, else none. */
export function defaultKeyId(table: KeyedTable | null): string {
  return keyOptions(table)[0]?.id ?? '';
}

/** The columns of the chosen key (`custom`: the user's own pick). */
export function keyColumns(table: KeyedTable | null, keyId: string, custom: string[]): string[] {
  if (keyId === CUSTOM_KEY) return [...custom];
  return keyOptions(table).find((k) => k.id === keyId)?.columns ?? [];
}

/** The key's columns no file column is mapped to (compared ignoring case). */
export function unmappedKeyColumns(key: string[], mappedTargets: string[]): string[] {
  const mapped = new Set(mappedTargets.filter(Boolean).map((t) => t.toLowerCase()));
  return key.filter((k) => !mapped.has(k.toLowerCase()));
}

/** Why the choice can't run, as an i18n key and its values; `null` when it can. */
export function matchProblem(
  mode: ExistingRows,
  key: string[],
  mappedTargets: string[],
  tableHasKey: boolean,
  onlyNewRows = false,
): { key: string; values?: Record<string, string | number> } | null {
  if (mode === 'insert') return null;
  const unavailable = modeUnavailable(mode, tableHasKey, onlyNewRows);
  if (unavailable) return { key: unavailable };
  if (!key.length) return { key: 'importData:existing.errors.pickKey' };
  const missing = unmappedKeyColumns(key, mappedTargets);
  if (missing.length) return { key: 'importData:existing.errors.unmapped', values: { columns: missing.join(', ') } };
  if (mode === 'update') {
    const keySet = new Set(key.map((k) => k.toLowerCase()));
    if (!mappedTargets.filter(Boolean).some((t) => !keySet.has(t.toLowerCase()))) return { key: 'importData:existing.errors.nothingToUpdate' };
  }
  return null;
}
