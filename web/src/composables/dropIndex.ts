import { invoke } from '@tauri-apps/api/core';
import { errorMessage } from '../api/client';
import { compareApi, type SyncConfirmItem, type SyncRunOptions, type SyncScript } from '../api/compare';
import type { TableSchema } from '../api/schema-types';
import type { IndexUsage, ObjectRef } from '../api/types';
import type { MenuItem } from '../components/ContextMenu.vue';
import { t } from '../i18n';
import { tb } from '../i18n/backend';
import { useConnectionsStore } from '../stores/connections';
import { indexUsageEntry, loadIndexUsage } from './indexUsage';

// "Eliminar índice…" (explorer tree and the "Índices" tab). The script comes
// from the engine's own schema-sync generator: the table as it is against the
// same table without that index (`schema_sync_script`), so each engine writes
// the right statement for each kind (a UNIQUE constraint, a full-text or
// memory-optimized index…). It runs like a schema sync (`schema_sync_run`).

export interface DropIndexTarget {
  connectionId: string;
  database: string;
  table: ObjectRef;
  index: string;
  /** What the dialog does: drop (the default), or disable / enable it
   *  (`Driver::index_toggle_script`). */
  mode?: IndexAction;
}

export type IndexAction = 'drop' | 'disable' | 'enable';

/** The index's usage, as last read for the table. */
export function indexUsageOf(target: DropIndexTarget): IndexUsage | null {
  return indexUsageEntry(target.connectionId, target.database, target.table)?.report?.indexes.find((i) => i.name === target.index) ?? null;
}

/** The menu item, or null where it isn't offered: engines without schema
 *  sync and read-only connections. The primary key shows it disabled. */
export function dropIndexItem(target: DropIndexTarget, open: (target: DropIndexTarget) => void, divided = true): MenuItem | null {
  const conns = useConnectionsStore();
  if (!conns.driverOf(target.connectionId)?.supports_schema_sync || conns.byId(target.connectionId)?.config.read_only) return null;
  const item: MenuItem = { label: t('explorer:indexes.drop.menu'), danger: true, divided, action: () => open(target) };
  return indexUsageOf(target)?.primary_key ? { ...item, disabled: true, hint: t('explorer:indexes.drop.pkHint') } : item;
}

/** "Deshabilitar índice…" or, on a disabled one, "Habilitar índice…"; null
 *  where the engine can't (`supports_index_toggle`), on read-only
 *  connections, and before the table's usage was read. */
export function toggleIndexItem(target: DropIndexTarget, open: (target: DropIndexTarget) => void): MenuItem | null {
  const conns = useConnectionsStore();
  const i = indexUsageOf(target);
  if (!i || !conns.driverOf(target.connectionId)?.supports_index_toggle || conns.byId(target.connectionId)?.config.read_only) return null;
  const mode: IndexAction = i.disabled ? 'enable' : 'disable';
  return { label: t(`explorer:indexes.${mode}.menu`), action: () => open({ ...target, mode }) };
}

/** The engine's statements that disable or enable the index. */
export async function toggleIndexScript(target: DropIndexTarget): Promise<SyncScript> {
  const index = indexUsageOf(target);
  if (!index) throw new Error(t('explorer:indexes.drop.indexNotFound', { name: target.index }));
  return invoke<SyncScript>('index_toggle_script', {
    args: { connection_id: target.connectionId, table: target.table, index, enable: target.mode === 'enable' },
  });
}

/** The script that drops the index, with the generator's warnings. */
export async function dropIndexScript(target: DropIndexTarget): Promise<SyncScript> {
  const conns = useConnectionsStore();
  if (!(await conns.ensureConnected(target.connectionId))) throw new Error(conns.live[target.connectionId]?.error ?? t('common:error'));
  const tables = await invoke<TableSchema[]>('database_schema', { args: { connection_id: target.connectionId, database: target.database } });
  const table = tables.find((x) => x.name === target.table.name && (x.schema ?? null) === (target.table.schema ?? null));
  if (!table) throw new Error(t('explorer:indexes.drop.tableNotFound', { table: target.table.name }));
  if (!table.indexes.some((i) => i.name === target.index)) throw new Error(t('explorer:indexes.drop.indexNotFound', { name: target.index }));
  const without: TableSchema = { ...table, indexes: table.indexes.filter((i) => i.name !== target.index) };
  return compareApi.script(target.connectionId, [{ op: 'alter', old: table, new: without }], [], []);
}

/** How a run went: the error of the statement that failed (null when it
 *  went through), or, on production without `confirmProduction`, the
 *  statements to confirm (nothing ran). */
export interface DropIndexRun { error: string | null; needsConfirmation: SyncConfirmItem[] | null }

/** Run the script. `runId` lets the caller cancel it: `cancel_query` on
 *  `sync:<runId>`. */
export async function runDropIndex(target: DropIndexTarget, statements: string[], runId: string = crypto.randomUUID(), opts: SyncRunOptions = {}): Promise<DropIndexRun> {
  try {
    const r = await compareApi.run(target.connectionId, target.database, statements, runId, opts);
    if (r.needs_confirmation?.length) return { error: null, needsConfirmation: r.needs_confirmation };
    if (r.failed) return { error: tb(r.failed[1]), needsConfirmation: null };
  } catch (e) {
    return { error: errorMessage(e), needsConfirmation: null };
  }
  // The table's indexes changed: the tree (columns, "Índices") and an open "Índices" tab.
  const conns = useConnectionsStore();
  const ref = target.table;
  conns.loadColumns(target.connectionId, target.database, { kind: ref.kind, schema: ref.schema, name: ref.name, parent: null }, true);
  loadIndexUsage(target.connectionId, target.database, ref, true);
  return { error: null, needsConfirmation: null };
}
