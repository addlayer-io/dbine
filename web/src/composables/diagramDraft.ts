import type { DbModel, Scope, TableChange } from '../api/compare';
import type { DiagramRef } from '../api/savedDiagrams';
import type { ForeignKeyDef, TableSchema } from '../api/schema-types';
import type { DriverInfo } from '../api/types';
import { keyOf, visibleTables } from './diagramLayout';
import { syncsKind } from './schemaSync';

// The ER diagram's edit draft (docs/er-diagram.md, "Editing"): every table of
// the database as it was loaded (`base`), the ALTER's starting point (`old`:
// the base, or the designer's normalized reading of it once the panel edited
// the table) and the table as it is now. The changes are derived from them,
// never logged, so undoing an edit by hand removes its change. The draft holds
// every table, also the ones a saved diagram hides: a deletion takes the
// relations of any table. Every operation returns a new draft and never
// mutates its inputs. No Vue or Tauri imports, so `node --test` loads it
// (diagramDraft.test.mjs).

export interface DraftEntry {
  /** `keyOf(schema, name)` as loaded, or `new:<n>` for a table drawn here. */
  id: string;
  /** As the database has it; null: a new table. */
  base: TableSchema | null;
  /** The ALTER's starting point: `base`, or the designer's normalized `base` once the panel edited it. */
  old: TableSchema | null;
  /** As it is now; null: dropped. */
  table: TableSchema | null;
}

export interface Draft { entries: DraftEntry[]; seq: number }

export interface ColumnRef extends DiagramRef { column: string }

/** A foreign key that depends on what is deleted: in `table`, at `index` of its `foreign_keys`. */
export interface Dependent { table: DiagramRef; index: number; fk: ForeignKeyDef }

export interface RelationDraft { from: ColumnRef; to: ColumnRef; name: string; on_delete: string | null; on_update: string | null }

export type RelationIssue = 'sameColumn' | 'exists' | 'typeMismatch' | 'targetNotUnique';

/** A deep copy. JSON, not structuredClone: the tables may come wrapped in a
 *  reactive list's proxies, which structuredClone refuses. */
const clone = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T;
const refOfTable = (t: TableSchema): DiagramRef => ({ schema: t.schema, name: t.name });
const qualifiedKey = (t: { schema: string | null; name: string }) => `${t.schema ?? ''}.${t.name}`;
const byQualified = (a: { schema: string | null; name: string }, b: { schema: string | null; name: string }) => {
  const x = qualifiedKey(a);
  const y = qualifiedKey(b);
  return x < y ? -1 : x > y ? 1 : 0;
};

export function startDraft(tables: TableSchema[]): Draft {
  return { entries: tables.map((t) => ({ id: keyOf(t.schema, t.name), base: t, old: t, table: t })), seq: 0 };
}

/** The tables as they are now, in entry order (dropped ones left out). */
export function currentTables(d: Draft): TableSchema[] {
  return d.entries.flatMap((e) => (e.table ? [e.table] : []));
}

/** The entry whose table is now `ref` (schema and name, exactly). */
export function entryOf(d: Draft, ref: DiagramRef): DraftEntry | undefined {
  return d.entries.find((e) => e.table && e.table.schema === ref.schema && e.table.name === ref.name);
}

/** JSON with object keys sorted: the same table whatever the key order. */
function canonical(v: unknown): string {
  return JSON.stringify(v, (_k, x) => (x && typeof x === 'object' && !Array.isArray(x)
    ? Object.fromEntries(Object.keys(x).sort().map((k) => [k, (x as Record<string, unknown>)[k]]))
    : x));
}

export function sameTable(a: TableSchema, b: TableSchema): boolean {
  return canonical(a) === canonical(b);
}

/** Drops (as the database has the table), then creates, then alters where something changed; each group by `schema.name`. */
export function draftChanges(d: Draft): TableChange[] {
  const drops: TableSchema[] = [];
  const creates: TableSchema[] = [];
  const alters: { old: TableSchema; new: TableSchema }[] = [];
  for (const e of d.entries) {
    if (e.base && !e.table) drops.push(e.base);
    else if (!e.base && e.table) creates.push(e.table);
    else if (e.base && e.table && !sameTable(e.old ?? e.base, e.table)) alters.push({ old: e.old ?? e.base, new: e.table });
  }
  return [
    ...drops.sort(byQualified).map((table) => ({ op: 'drop' as const, table })),
    ...creates.sort(byQualified).map((table) => ({ op: 'create' as const, table })),
    ...alters.sort((a, b) => byQualified(a.new, b.new)).map((x) => ({ op: 'alter' as const, old: x.old, new: x.new })),
  ];
}

/** Another current table has that schema and name (case-insensitive); a dropped one doesn't count. */
export function nameTaken(d: Draft, ref: DiagramRef, exceptId: string | null): boolean {
  const s = (ref.schema ?? '').toLowerCase();
  const n = ref.name.toLowerCase();
  return d.entries.some((e) => e.table && e.id !== exceptId
    && (e.table.schema ?? '').toLowerCase() === s && e.table.name.toLowerCase() === n);
}

export function addTable(d: Draft, table: TableSchema): Draft {
  const seq = d.seq + 1;
  return { entries: [...d.entries, { id: `new:${seq}`, base: null, old: null, table: clone(table) }], seq };
}

/** The entry a relation of `holder` points to, among the current tables: its schema (or the
 *  holder's) and table, exactly, then ignoring case, then by a name only one table has
 *  (DatabaseDiagram's rule: engines don't always say which schema a reference points to). */
function targetOf(entries: DraftEntry[], holder: TableSchema, fk: ForeignKeyDef): DraftEntry | undefined {
  const live = entries.filter((e) => e.table);
  const s = fk.ref_schema ?? holder.schema;
  const exact = live.find((e) => e.table!.schema === s && e.table!.name === fk.ref_table);
  if (exact) return exact;
  const lower = `${s ?? ''}.${fk.ref_table}`.toLowerCase();
  const loose = live.find((e) => qualifiedKey(e.table!).toLowerCase() === lower);
  if (loose) return loose;
  const named = live.filter((e) => e.table!.name.toLowerCase() === fk.ref_table.toLowerCase());
  return named.length === 1 ? named[0] : undefined;
}

/** The draft with `keep` deciding, per foreign key of every current table, whether it stays
 *  (tables whose keys all stay are left as they were). */
function filterRelations(entries: DraftEntry[], keep: (holder: DraftEntry, fk: ForeignKeyDef, index: number) => boolean): DraftEntry[] {
  return entries.map((e) => {
    if (!e.table) return e;
    const fks = e.table.foreign_keys.filter((fk, i) => keep(e, fk, i));
    return fks.length === e.table.foreign_keys.length ? e : { ...e, table: { ...clone(e.table), foreign_keys: clone(fks) } };
  });
}

/** Relations that go with the table (from other tables to it) or with its column (from or to it,
 *  its own included); by `schema.name`, then index. */
export function dependents(d: Draft, ref: DiagramRef, column?: string): Dependent[] {
  const self = entryOf(d, ref);
  if (!self) return [];
  const out: Dependent[] = [];
  for (const e of d.entries) {
    if (!e.table) continue;
    e.table.foreign_keys.forEach((fk, index) => {
      const to = targetOf(d.entries, e.table!, fk) === self;
      const hit = column === undefined
        ? to && e !== self
        : (e === self && fk.columns.includes(column)) || (to && fk.ref_columns.includes(column));
      if (hit) out.push({ table: refOfTable(e.table!), index, fk });
    });
  }
  return out.sort((a, b) => byQualified(a.table, b.table) || a.index - b.index);
}

/** A new table leaves the draft; a loaded one is dropped. The relations to it go. */
export function dropTable(d: Draft, id: string): Draft {
  const self = d.entries.find((e) => e.id === id);
  if (!self?.table) return d;
  const gone = new Set(dependents(d, refOfTable(self.table)).map((x) => `${qualifiedKey(x.table)}\u0000${x.index}`));
  let entries = filterRelations(d.entries, (h, _fk, i) => !gone.has(`${qualifiedKey(h.table!)}\u0000${i}`));
  entries = self.base ? entries.map((e) => (e.id === id ? { ...e, table: null } : e)) : entries.filter((e) => e.id !== id);
  return { ...d, entries };
}

/** The column, its primary key membership (null when empty), the indexes on it and every relation from or to it. */
export function dropColumn(d: Draft, id: string, column: string): Draft {
  const self = d.entries.find((e) => e.id === id);
  if (!self?.table) return d;
  const gone = new Set(dependents(d, refOfTable(self.table), column).map((x) => `${qualifiedKey(x.table)}\u0000${x.index}`));
  const entries = filterRelations(d.entries, (h, _fk, i) => !gone.has(`${qualifiedKey(h.table!)}\u0000${i}`)).map((e) => {
    if (e.id !== id || !e.table) return e;
    const t = clone(e.table);
    t.columns = t.columns.filter((c) => c.name !== column);
    if (t.primary_key) {
      const cols = t.primary_key.columns.filter((c) => c !== column);
      t.primary_key = cols.length ? { ...t.primary_key, columns: cols } : null;
    }
    t.indexes = t.indexes.filter((ix) => !ix.columns.includes(column)).map((ix) => (
      ix.include?.includes(column) ? { ...ix, include: ix.include.filter((c) => c !== column) } : ix));
    return { ...e, table: t };
  });
  return { ...d, entries };
}

export function dropRelation(d: Draft, id: string, index: number): Draft {
  return {
    ...d,
    entries: d.entries.map((e) => {
      if (e.id !== id || !e.table || index < 0 || index >= e.table.foreign_keys.length) return e;
      const t = clone(e.table);
      t.foreign_keys.splice(index, 1);
      return { ...e, table: t };
    }),
  };
}

/** A foreign key from `r.from`'s column to `r.to`'s. */
export function addRelation(d: Draft, r: RelationDraft): Draft {
  const self = entryOf(d, r.from);
  if (!self?.table) return d;
  const fk: ForeignKeyDef = {
    name: r.name, columns: [r.from.column], ref_schema: r.to.schema, ref_table: r.to.name, ref_columns: [r.to.column],
    on_delete: r.on_delete, on_update: r.on_update,
  };
  return {
    ...d,
    entries: d.entries.map((e) => (e === self ? { ...e, table: { ...clone(e.table!), foreign_keys: [...clone(e.table!.foreign_keys), fk] } } : e)),
  };
}

/** The panel's result for an entry. A table drawn here may be renamed: relations to it follow.
 *  Relations elsewhere to columns it no longer has go, and come back in `dropped`. On a loaded
 *  table, `baseline` (the designer's reading of the database's table) becomes the ALTER's start. */
export function applyEdit(d: Draft, id: string, table: TableSchema, baseline: TableSchema | null): { draft: Draft; dropped: Dependent[] } {
  const self = d.entries.find((e) => e.id === id);
  if (!self?.table) return { draft: d, dropped: [] };
  const before = self.table;
  // Who points to it now, decided before it changes.
  const pointing = new Map<DraftEntry, Set<number>>();
  for (const e of d.entries) {
    if (!e.table || e === self) continue;
    e.table.foreign_keys.forEach((fk, i) => {
      if (targetOf(d.entries, e.table!, fk) !== self) return;
      const set = pointing.get(e) ?? new Set<number>();
      set.add(i);
      pointing.set(e, set);
    });
  }
  const renamed = before.schema !== table.schema || before.name !== table.name;
  const have = new Set(table.columns.map((c) => c.name));
  const dropped: Dependent[] = [];
  const entries = d.entries.map((e) => {
    if (e === self) return { ...e, table: clone(table), old: e.base ? (baseline ? clone(baseline) : e.old) : null };
    const at = pointing.get(e);
    if (!at || !e.table) return e;
    const t = clone(e.table);
    const fks: ForeignKeyDef[] = [];
    t.foreign_keys.forEach((fk, i) => {
      if (!at.has(i)) { fks.push(fk); return; }
      if (fk.ref_columns.some((c) => !have.has(c))) {
        dropped.push({ table: refOfTable(e.table!), index: i, fk: e.table!.foreign_keys[i] });
        return;
      }
      if (renamed) {
        fk.ref_table = table.name;
        if (fk.ref_schema !== null || table.schema !== t.schema) fk.ref_schema = table.schema;
      }
      fks.push(fk);
    });
    t.foreign_keys = fks;
    return { ...e, table: t };
  });
  dropped.sort((a, b) => byQualified(a.table, b.table) || a.index - b.index);
  return { draft: { ...d, entries }, dropped };
}

const typeKey = (t: string) => t.toLowerCase().replace(/\s+/g, '');

/** What stands in the way of a relation from `from` to `to`: `sameColumn` and `exists` block,
 *  `typeMismatch` and `targetNotUnique` are warnings. */
export function relationIssues(d: Draft, from: ColumnRef, to: ColumnRef): RelationIssue[] {
  if (from.schema === to.schema && from.name === to.name && from.column === to.column) return ['sameColumn'];
  const out: RelationIssue[] = [];
  const src = entryOf(d, from);
  const dst = entryOf(d, to);
  if (src?.table && dst && src.table.foreign_keys.some((fk) => targetOf(d.entries, src.table!, fk) === dst
    && fk.columns.length === 1 && fk.columns[0] === from.column && fk.ref_columns.length === 1 && fk.ref_columns[0] === to.column)) {
    out.push('exists');
  }
  const a = src?.table?.columns.find((c) => c.name === from.column);
  const b = dst?.table?.columns.find((c) => c.name === to.column);
  if (a && b && typeKey(a.data_type) !== typeKey(b.data_type)) out.push('typeMismatch');
  const t = dst?.table;
  const unique = !!t && ((t.primary_key?.columns.length === 1 && t.primary_key.columns[0] === to.column)
    || t.indexes.some((ix) => ix.unique && ix.columns.length === 1 && ix.columns[0] === to.column));
  if (!unique) out.push('targetNotUnique');
  return out;
}

/** `orders(customer_id) → customers(id)`, qualified when a schema is set. */
export function relationText(from: DiagramRef, fk: ForeignKeyDef): string {
  const q = (schema: string | null, name: string) => (schema ? `${schema}.${name}` : name);
  return `${q(from.schema, from.name)}(${fk.columns.join(', ')}) → ${q(fk.ref_schema ?? from.schema, fk.ref_table)}(${fk.ref_columns.join(', ')})`;
}

/** A free name for a new relation, as the engine would name it: PostgreSQL's `{table}_{columns}_fkey`,
 *  InnoDB's `{table}_ibfk_{n}`, `FK_{table}_{refTable}` on SQL Server, Sybase and Oracle,
 *  `fk_{table}_{refTable}` elsewhere; cut to the engine's length, uppercased where it folds to upper. */
export function proposeFkName(d: Draft, from: ColumnRef, to: DiagramRef, dialect: string, fold: 'lower' | 'upper' | 'none'): string {
  const taken = new Set<string>();
  for (const t of currentTables(d)) {
    if (t.schema !== from.schema) continue;
    for (const fk of t.foreign_keys) if (fk.name) taken.add(fk.name.toLowerCase());
    for (const ix of t.indexes) taken.add(ix.name.toLowerCase());
    if (t.primary_key?.name) taken.add(t.primary_key.name.toLowerCase());
  }
  const shape = (s: string) => (fold === 'upper' ? s.toUpperCase() : s);
  const free = (s: string) => !taken.has(s.toLowerCase());
  if (dialect === 'mysql') {
    const max = 64;
    for (let n = 1; ; n++) {
      const tail = `_ibfk_${n}`;
      const name = shape(`${from.name.slice(0, max - tail.length)}${tail}`);
      if (free(name)) return name;
    }
  }
  const [base, max] = dialect === 'postgres' ? [`${from.name}_${from.column}_fkey`, 63]
    : dialect === 'mssql' || dialect === 'sybase' ? [`FK_${from.name}_${to.name}`, 128]
      : dialect === 'oracle' ? [`FK_${from.name}_${to.name}`, 30]
        : [`fk_${from.name}_${to.name}`, 63];
  const first = shape(base.slice(0, max));
  if (free(first)) return first;
  for (let n = 2; ; n++) {
    const tail = `_${n}`;
    const name = shape(`${base.slice(0, max - tail.length)}${tail}`);
    if (free(name)) return name;
  }
}

/** Card marks by `keyOf`: tables drawn here and tables with changes (unchanged and dropped ones: none). */
export function editMarks(d: Draft): Record<string, 'new' | 'changed'> {
  const out: Record<string, 'new' | 'changed'> = {};
  for (const e of d.entries) {
    if (!e.table) continue;
    if (!e.base) out[keyOf(e.table.schema, e.table.name)] = 'new';
    else if (!sameTable(e.old ?? e.base, e.table)) out[keyOf(e.table.schema, e.table.name)] = 'changed';
  }
  return out;
}

/** Whether the diagram can be edited: a designer whose kind the engine syncs, on a writable connection. */
export function canEditDiagram(
  driver: Pick<DriverInfo, 'designer' | 'supports_schema_sync' | 'schema_sync_kinds'> | null | undefined,
  conn: { config: { read_only: boolean } } | null | undefined,
): 'ok' | 'readOnly' | 'unsupported' {
  if (!driver?.designer || !syncsKind(driver, driver.designer.kind)) return 'unsupported';
  return conn?.config.read_only ? 'readOnly' : 'ok';
}

/** After a run: keep the draft when nothing changed in the database, else load it again. */
export function afterRun(r: { done: number; failed: [number, string] | null; rolled_back?: boolean }): 'keep' | 'reload' {
  if (!r.failed) return 'reload';
  return r.rolled_back || r.done === 0 ? 'keep' : 'reload';
}

/** What the changes drop with its data: whole tables (`schema.table`) and columns (`schema.table.column`). */
export function lostData(changes: TableChange[]): string[] {
  const q = (t: TableSchema) => (t.schema ? `${t.schema}.${t.name}` : t.name);
  const out: string[] = [];
  for (const c of changes) {
    if (c.op === 'drop') out.push(q(c.table));
    else if (c.op === 'alter') {
      const kept = new Set(c.new.columns.map((x) => x.name));
      for (const x of c.old.columns) if (!kept.has(x.name)) out.push(`${q(c.new)}.${x.name}`);
    }
  }
  return out;
}

/** The diagram's model as it will be (pending changes applied, dropped tables out), cut to `subset`, with its scope:
 *  schemas 'all', kinds = its tables' kinds sorted (['table'] when none), objects = its tables or 'all' without a subset. */
export function diagramSnapshot(tables: TableSchema[], subset: DiagramRef[] | null, driver: string): { model: DbModel; scope: Scope } {
  const shown = visibleTables(tables, subset);
  const kinds = [...new Set(shown.map((t) => t.kind || 'table'))].sort();
  return {
    model: { driver, tables: clone(shown), objects: [] },
    scope: {
      schemas: 'all',
      kinds: kinds.length ? kinds : ['table'],
      objects: subset ? shown.map((t) => ({ schema: t.schema, kind: t.kind || 'table', name: t.name })) : 'all',
    },
  };
}
