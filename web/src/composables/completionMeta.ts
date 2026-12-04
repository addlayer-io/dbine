// What SQL completion knows about a table beyond its column names (the
// smarter completion of CodeEditor.vue): each column's type, whether it is
// part of the primary key, an identity or a computed column, and the
// table's foreign keys. Two inputs feed it: `database_schema` (keys and
// foreign keys, read once per database where the engine gives them without
// a bill) and the explorer's columns store (any table whose columns are
// loaded). Kept free of stores so it can be tested with `node --test`;
// completionTables.ts holds the reactive cache the hosts read.
import type { ForeignKeyDef, TableSchema } from '../api/schema-types';
import type { ColumnInfo, DriverInfo } from '../api/types';

export interface ColumnMeta {
  name: string;
  /** As the engine spells it. */
  type: string;
  /** Part of the primary key. */
  key: boolean;
  /** The server numbers it (auto-increment, identity). */
  identity: boolean;
  /** Computed by the server (a generated column, SQL Server's rowversion…). */
  generated: boolean;
}

export interface TableMeta {
  schema: string | null;
  name: string;
  columns: ColumnMeta[];
  foreignKeys: ForeignKeyDef[];
}

/** A foreign key seen from one table, in either direction. */
export interface Relation {
  other: TableMeta;
  /** This table's columns, in the key's order. */
  columns: string[];
  /** The other table's columns, paired with `columns`. */
  otherColumns: string[];
  /** This table holds the key (it references `other`). */
  outgoing: boolean;
  /** The constraint's name, when the engine reports one. */
  name: string | null;
}

export interface MetaIndex {
  /** The table a path names (`[schema, name]` or `[name]`; a longer path
   *  uses its last two parts): the exact spelling first, then any case; a
   *  bare name only when one table has it. */
  table(path: readonly string[]): TableMeta | null;
  /** The table's foreign keys and the ones that reference it. */
  relations(path: readonly string[]): Relation[];
}

/** The server numbers the column: auto-increment or `… AS IDENTITY`. */
export function isIdentity(type: string, autoIncrement: boolean): boolean {
  return autoIncrement || /\bas\s+identity\b/i.test(type);
}

/** `timestamp` is a row version, written by the server: on SQL Server's
 *  dialect and on SAP ASE (driver `sybase`). SAP SQL Anywhere shares ASE's
 *  `sybase` dialect, but its `timestamp` is a date, so the driver decides.
 *  Also the grid's edit keys' rule (gridEdit.comparableType). */
export function rowversionTimestamp(dialect: string, driverId: string): boolean {
  return dialect === 'mssql' || (dialect === 'sybase' && driverId === 'sybase');
}

/** The server computes the column, so it is never written: SQL Server's
 *  `AS (…) [PERSISTED]`, `GENERATED ALWAYS AS (…)`, a system-versioned
 *  period (`GENERATED ALWAYS AS ROW START`) and `rowversion`, plus
 *  `timestamp` where it means rowversion (rowversionTimestamp). An
 *  identity (`GENERATED ALWAYS AS IDENTITY`) isn't computed: isIdentity. */
export function isGenerated(type: string, dialect: string, driverId = ''): boolean {
  if (/^\s*as\b/i.test(type)) return true;
  if (/\bgenerated\s+always\s+as\s*\(/i.test(type) || /\bgenerated\s+always\s+as\s+row\b/i.test(type)) return true;
  if (/^\s*rowversion\b/i.test(type)) return true;
  return rowversionTimestamp(dialect, driverId) && /^\s*timestamp\s*$/i.test(type);
}

/** A table of `database_schema` (`driverId`: see rowversionTimestamp). */
export function metaFromSchema(t: TableSchema, dialect: string, driverId = ''): TableMeta {
  const key = new Set((t.primary_key?.columns ?? []).map((c) => c.toLowerCase()));
  return {
    schema: t.schema,
    name: t.name,
    columns: t.columns.map((c) => ({
      name: c.name,
      type: c.data_type,
      key: key.has(c.name.toLowerCase()),
      identity: isIdentity(c.data_type, c.auto_increment),
      generated: isGenerated(c.data_type, dialect, driverId),
    })),
    foreignKeys: t.foreign_keys,
  };
}

const fromSchemaMemo = new WeakMap<readonly TableSchema[], { dialect: string; driverId: string; metas: TableMeta[] }>();

/** Every table of a `database_schema` answer, memoized per answer. */
export function metasFromSchema(tables: readonly TableSchema[], dialect: string, driverId = ''): TableMeta[] {
  const hit = fromSchemaMemo.get(tables);
  if (hit && hit.dialect === dialect && hit.driverId === driverId) return hit.metas;
  const metas = tables.map((t) => metaFromSchema(t, dialect, driverId));
  fromSchemaMemo.set(tables, { dialect, driverId, metas });
  return metas;
}

/** A table whose columns the explorer loaded (no foreign keys there). */
export function metaFromColumns(schema: string | null, name: string, cols: readonly ColumnInfo[], dialect: string, driverId = ''): TableMeta {
  return {
    schema,
    name,
    columns: cols.map((c) => ({
      name: c.name,
      type: c.data_type,
      key: c.primary_key,
      identity: isIdentity(c.data_type, c.auto_increment),
      generated: isGenerated(c.data_type, dialect, driverId),
    })),
    foreignKeys: [],
  };
}

const lower = (s: string | null | undefined) => (s ?? '').toLowerCase();

/** Both inputs as one list: `database_schema`'s tables first (they carry the
 *  keys), then the columns store's tables it didn't give. */
export function mergeMeta(fromSchema: readonly TableMeta[], fromColumns: readonly TableMeta[]): TableMeta[] {
  if (!fromColumns.length) return [...fromSchema];
  const seen = new Set(fromSchema.map((t) => `${lower(t.schema)}\u0000${lower(t.name)}`));
  return [...fromSchema, ...fromColumns.filter((t) => !seen.has(`${lower(t.schema)}\u0000${lower(t.name)}`))];
}

/** The lookups completion makes over a list of tables. */
export function metaIndex(tables: readonly TableMeta[]): MetaIndex {
  const byName = new Map<string, TableMeta[]>();
  for (const t of tables) {
    const k = lower(t.name);
    const list = byName.get(k);
    if (list) list.push(t);
    else byName.set(k, [t]);
  }
  const find = (schema: string | null, name: string): TableMeta | null => {
    const all = (byName.get(lower(name)) ?? []).filter((t) => schema === null || lower(t.schema) === lower(schema));
    if (!all.length) return null;
    const exact = all.filter((t) => t.name === name && (schema === null || t.schema === schema));
    if (exact.length === 1) return exact[0];
    if (exact.length > 1) return null;
    return all.length === 1 ? all[0] : null;
  };
  const table = (path: readonly string[]): TableMeta | null => {
    if (!path.length) return null;
    const name = path[path.length - 1];
    return find(path.length > 1 ? path[path.length - 2] : null, name);
  };
  /** The table a foreign key references: in the key's schema (else the
   *  holder's), else by its bare name. */
  const target = (holder: TableMeta, fk: ForeignKeyDef) => find(fk.ref_schema ?? holder.schema, fk.ref_table) ?? find(null, fk.ref_table);
  /** A key that names no referenced columns (SQLite's bare `REFERENCES t`):
   *  the parent's primary key. */
  const referenced = (parent: TableMeta, fk: ForeignKeyDef) =>
    fk.ref_columns.length ? fk.ref_columns : parent.columns.filter((c) => c.key).map((c) => c.name);

  const memo = new Map<TableMeta, Relation[]>();
  const relationsOf = (t: TableMeta): Relation[] => {
    const hit = memo.get(t);
    if (hit) return hit;
    const out: Relation[] = [];
    for (const fk of t.foreignKeys) {
      const parent = target(t, fk);
      if (!parent) continue;
      const other = referenced(parent, fk);
      if (!fk.columns.length || other.length !== fk.columns.length) continue;
      out.push({ other: parent, columns: fk.columns, otherColumns: other, outgoing: true, name: fk.name });
    }
    for (const child of tables) {
      for (const fk of child.foreignKeys) {
        if (target(child, fk) !== t) continue;
        const mine = referenced(t, fk);
        if (!fk.columns.length || mine.length !== fk.columns.length) continue;
        out.push({ other: child, columns: mine, otherColumns: fk.columns, outgoing: false, name: fk.name });
      }
    }
    memo.set(t, out);
    return out;
  };
  return {
    table,
    relations: (path) => {
      const t = table(path);
      return t ? relationsOf(t) : [];
    },
  };
}

/** Whether to read `database_schema` for completion: the engine reports
 *  foreign keys and its metadata reads aren't billed (BigQuery's are). */
export function schemaWanted(d: Pick<DriverInfo, 'capabilities'> | undefined): boolean {
  return !!d?.capabilities.foreign_keys && !d.capabilities.billed_metadata;
}
