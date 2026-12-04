import { ElMessage, ElMessageBox } from 'element-plus';
import { errorMessage } from '../api/client';
import type { SavedDiagram } from '../api/savedDiagrams';
import { t } from '../i18n';
import { confirmNative } from '../native';
import { dbKey, useConnectionsStore } from '../stores/connections';
import { closeGuards, useTabsStore, type Tab } from '../stores/tabs';
import { emptyLayout, uniqueName } from './diagramLayout';

// The "Diagramas" node's actions (explorer menus, the diagram tab).

/** A tab's autosave in flight, per diagram, so deleting or duplicating waits for it. */
export const diagramSaves = new Map<string, Promise<unknown>>();

/** The names a database's diagrams already use. */
function namesIn(connectionId: string, database: string): string[] {
  return (useConnectionsStore().diagrams[dbKey(connectionId, database)]?.items ?? []).map((d) => d.name);
}

/** "Nuevo diagrama": saved at once with a free default name (the whole database), then opened. */
export async function newDiagram(connectionId: string, database: string) {
  const conns = useConnectionsStore();
  try {
    await conns.loadDiagrams(connectionId, database);
    const saved = await conns.saveDiagram({
      id: '', connection_id: connectionId, database,
      name: uniqueName(namesIn(connectionId, database), t('diagram:saved.defaultName')),
      layout: emptyLayout(), created_at: '', updated_at: '',
    });
    openSavedDiagram(saved);
  } catch (e) { ElMessage.error(errorMessage(e)); }
}

export function openSavedDiagram(d: SavedDiagram) {
  useTabsStore().openDiagram(d.connection_id, d.database, d.id);
}

export async function renameSavedDiagram(d: SavedDiagram) {
  const conns = useConnectionsStore();
  let value: string;
  try {
    ({ value } = await ElMessageBox.prompt(t('diagram:saved.renamePrompt'), t('diagram:saved.renameTitle'), {
      inputValue: d.name, confirmButtonText: t('common:rename'), cancelButtonText: t('common:cancel'),
      inputValidator: (v) => !!v?.trim() || t('core:actions.nameRequired'),
    }));
  } catch { return; }
  try { await conns.renameDiagram(d.id, value.trim()); } catch (e) { ElMessage.error(errorMessage(e)); }
}

/** The same tables, positions, zoom and notes under a new name, opened in its own tab. */
export async function duplicateSavedDiagram(d: SavedDiagram) {
  const conns = useConnectionsStore();
  const names = new Set(namesIn(d.connection_id, d.database));
  let name = t('core:actions.copyName', { name: d.name });
  for (let n = 2; names.has(name); n++) name = t('core:actions.copyNameN', { name: d.name, n });
  try {
    await diagramSaves.get(d.id);
    openSavedDiagram(await conns.duplicateDiagram(d.id, name));
  } catch (e) { ElMessage.error(errorMessage(e)); }
}

/** Only the diagram goes: the database doesn't change. */
export async function deleteSavedDiagram(d: SavedDiagram) {
  const ok = await confirmNative(t('diagram:saved.deleteConfirm', { name: d.name }), {
    title: t('diagram:saved.deleteTitle'), okLabel: t('diagram:saved.delete'),
  });
  if (!ok) return;
  const conns = useConnectionsStore();
  const tabs = useTabsStore();
  const open = (x: Tab) => x.kind === 'diagram' && x.diagramId === d.id;
  // Its tab may hold edits not applied yet: it asks first.
  for (const x of tabs.tabs.filter(open)) {
    const guard = closeGuards.get(x.id);
    if (guard && !(await guard())) return;
  }
  tabs.closeWhere(open);
  try {
    await diagramSaves.get(d.id);
    await conns.deleteDiagram(d);
  } catch (e) { ElMessage.error(errorMessage(e)); }
}
