import { api } from '../api/client';
import { notebookApi } from '../api/notebook';
import { projectsApi } from '../api/projects';
import { stillThere } from '../stores/closedTabs';
import { useConnectionsStore } from '../stores/connections';
import { useProjectsStore } from '../stores/projects';
import { useTabsStore } from '../stores/tabs';

/** "Reabrir la pestaña cerrada" (⌘⇧T, the tab strip's menu, the palette):
 *  the last closed tab whose connection, project, file, saved query or
 *  object is still there comes back; the ones that aren't are skipped (and
 *  dropped). */
export async function reopenClosedTab(): Promise<boolean> {
  const tabs = useTabsStore();
  const conns = useConnectionsStore();
  const projects = useProjectsStore();
  return tabs.reopenClosed((t) => stillThere(t, {
    connection: (id) => !!conns.byId(id),
    query: async (id) => {
      const q = await api.getQuery(id).catch(() => null);
      // Its title comes from the connection's list of queries.
      if (q) await conns.loadQueries(q.connection_id, q.database).catch(() => {});
      return !!q;
    },
    project: (id) => !!projects.byId(id),
    projectFile: (id, path) => projectsApi.statFiles(id, [path]).then((s) => !!s[0]?.exists, () => false),
    file: (path) => notebookApi.read(path).then(() => true, () => false),
    object: async (c, d, o) => {
      // Only a lookup that can tell says it's gone (not connected, or an
      // engine read by key: the tab opens and says so itself).
      if (!conns.isConnected(c) || conns.driverOf(c)?.key_search) return true;
      if (await conns.findObject(c, d, o.schema, o.name, [o.kind]).catch(() => null)) return true;
      return !conns.missing(c, d, o.schema ? `${o.schema}.${o.name}` : o.name);
    },
  }));
}
