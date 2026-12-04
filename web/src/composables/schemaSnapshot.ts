import { save } from '@tauri-apps/plugin-dialog';
import { ElMessage } from 'element-plus';
import { t } from '../i18n';
import { tb } from '../i18n/backend';
import { errorMessage } from '../api/client';
import { compareApi, type DbModel, type Scope, type SideOrigin, type SnapshotSaved, type SnapshotSource } from '../api/compare';
import { useConnectionsStore } from '../stores/connections';
import { runTask } from '../stores/tasks';
import { snapshotFileName } from './compareSides';

// "Guardar snapshot del esquema…": a database's schema (or a side of the
// Compare view, or a diagram's tables) saved as a `*.dbine-schema.json`
// file, one side of a later comparison. Schema only, never data. It runs as
// a task: reading a large database's schema takes a while.

const FILTERS = () => [{ name: t('compare:source.snapshot'), extensions: ['dbine-schema.json', 'json'] }];

async function saveAs(database: string, connectionId: string | undefined, source: SnapshotSource) {
  let path: string | null;
  try {
    path = await save({ defaultPath: snapshotFileName(database), filters: FILTERS() });
  } catch (e) {
    ElMessage.error(errorMessage(e));
    return;
  }
  if (!path) return;
  const target = path;
  const name = database || (connectionId ? useConnectionsStore().byId(connectionId)?.name : '') || '';
  const { promise } = runTask<SnapshotSaved>({
    kind: 'schema-snapshot',
    title: t('tasks:schemaSnapshot.title', { name }),
    connectionId,
    database,
    run: async (task) => {
      const r = await compareApi.snapshotSave(target, source);
      for (const w of r.warnings) task.log(tb(w), 'warn');
      return r;
    },
    summary: (r) => t('compare:snapshotSaved', { tables: r.tables, objects: r.objects }),
  });
  await promise.catch(() => {});
}

/** A live database's schema, read now. */
export async function saveLiveSnapshot(connectionId: string, database: string): Promise<void> {
  await saveAs(database, connectionId, { from: 'live', connection_id: connectionId, database, schemas: [] });
}

/** A model already loaded (a side of the Compare view, as loaded), with the
 *  scope it covers. */
export async function saveModelSnapshot(model: DbModel, origin: SideOrigin, scope: Scope | null): Promise<void> {
  await saveAs(origin.database, undefined, {
    from: 'model',
    model: { driver: model.driver, tables: model.tables, objects: model.objects },
    database: origin.database,
    engine_version: origin.engine_version ?? null,
    scope,
    managed: origin.managed,
  });
}
