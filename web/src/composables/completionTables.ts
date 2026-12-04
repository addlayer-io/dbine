import { shallowReactive, toRaw } from 'vue';
import type { TableSchema } from '../api/schema-types';
import type { ColumnInfo } from '../api/types';
import { dbKey, objKey, useConnectionsStore } from '../stores/connections';
import { mergeMeta, metaFromColumns, metasFromSchema, schemaWanted, type TableMeta } from './completionMeta';
import { relationsSchema } from './fkJump';
import { RETRY_MS } from './functionCatalog';

// The table metadata of each connection and database for the editors'
// smarter completion (CodeEditor's `tables`): `database_schema` (keys,
// identity and foreign keys) read once per database on the first need
// (`needSchema`), only where the engine reports foreign keys without
// billing the read, through the FK jump's 5-minute cache
// (fkJump.relationsSchema); plus every table whose columns the explorer
// has loaded. Kept for the connection as it is now, as functionCatalog.ts
// does: a reconnect reads it again; a failed read waits RETRY_MS.

interface SchemaEntry {
  /** The store's `live` entry it was read for. */
  live: object | undefined;
  tables: TableSchema[] | null;
  loading: boolean;
  failedAt: number;
}

const entries = shallowReactive(new Map<string, SchemaEntry>());

function liveOf(connectionId: string): object | undefined {
  const live = useConnectionsStore().live[connectionId];
  return live ? toRaw(live) : undefined;
}

/** A loaded table's metadata, per columns array (a reload replaces it). */
const fromColumns = new WeakMap<readonly ColumnInfo[], TableMeta>();
/** The last answer per database and what it was made of: the same inputs
 *  give the same array, so an editor's `tables` changes only when they do. */
const lastOf = new Map<string, { schema: TableMeta[]; loaded: TableMeta[]; result: TableMeta[] }>();
const NO_TABLES: TableMeta[] = [];

/** What completion knows of the database's tables. Reactive: hosts pass it
 *  to CodeEditor's `tables`. */
export function completionTables(connectionId: string | null | undefined, database: string): TableMeta[] {
  if (!connectionId) return [];
  const conns = useConnectionsStore();
  const driver = conns.driverOf(connectionId);
  const dialect = driver?.dialect ?? '';
  // The driver tells SAP ASE from SAP SQL Anywhere (completionMeta.isGenerated).
  const driverId = driver?.id ?? '';
  const e = entries.get(dbKey(connectionId, database));
  const schema = e?.tables && e.live === liveOf(connectionId) ? metasFromSchema(e.tables, dialect, driverId) : NO_TABLES;
  const loaded: TableMeta[] = [];
  for (const o of conns.knownObjects(connectionId, database)) {
    const items = conns.columns[objKey(connectionId, database, o.schema, o.name)]?.items;
    if (!items?.length) continue;
    const raw = toRaw(items);
    let meta = fromColumns.get(raw);
    if (!meta) {
      meta = metaFromColumns(o.schema, o.name, raw, dialect, driverId);
      fromColumns.set(raw, meta);
    }
    loaded.push(meta);
  }
  const key = dbKey(connectionId, database);
  const last = lastOf.get(key);
  if (last && last.schema === schema && last.loaded.length === loaded.length && last.loaded.every((m, i) => m === loaded[i])) return last.result;
  const result = mergeMeta(schema, loaded);
  lastOf.set(key, { schema, loaded, result });
  return result;
}

/** Read the database's keys (CodeEditor's `needSchema`): once per
 *  connection as it is now, only when it is open and its engine gives
 *  foreign keys without a bill (completionMeta.schemaWanted). */
export function loadCompletionSchema(connectionId: string | null | undefined, database: string): void {
  if (!connectionId) return;
  const conns = useConnectionsStore();
  if (!conns.isConnected(connectionId) || !schemaWanted(conns.driverOf(connectionId))) return;
  const key = dbKey(connectionId, database);
  const live = liveOf(connectionId);
  const e = entries.get(key);
  if (e && e.live === live && (e.tables || e.loading || Date.now() - e.failedAt < RETRY_MS)) return;
  entries.set(key, { live, tables: null, loading: true, failedAt: 0 });
  const settle = (tables: TableSchema[] | null) => {
    if (entries.get(key)?.live !== live) return;
    entries.set(key, { live, tables, loading: false, failedAt: tables ? 0 : Date.now() });
  };
  relationsSchema(connectionId, database).then(settle, () => settle(null));
}
