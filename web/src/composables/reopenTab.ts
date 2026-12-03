import { api } from '../api/client';
import { useConnectionsStore } from '../stores/connections';
import { useProjectsStore } from '../stores/projects';
import { useTabsStore, type Tab } from '../stores/tabs';

/** "Reabrir la pestaña cerrada" (⌘⇧T, the tab strip's menu, the palette):
 *  the last closed tab whose connection, project or saved query is still
 *  there comes back; the ones that aren't are skipped (and dropped). */
export async function reopenClosedTab(): Promise<boolean> {
  const tabs = useTabsStore();
  const conns = useConnectionsStore();
  const projects = useProjectsStore();
  return tabs.reopenClosed(async (t: Tab) => {
    switch (t.kind) {
      case 'query': {
        if (!conns.byId(t.connectionId)) return false;
        await api.getQuery(t.queryId);
        // Its title comes from the connection's list of queries.
        await conns.loadQueries(t.connectionId, t.database).catch(() => {});
        return true;
      }
      case 'object': return !!conns.byId(t.connectionId);
      case 'file': return !!projects.byId(t.projectId);
      case 'notebook': return !t.projectId || !!projects.byId(t.projectId);
      default: return false;
    }
  });
}
