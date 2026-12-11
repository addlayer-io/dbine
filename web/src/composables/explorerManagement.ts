import type { SavedConnection } from '../api/types';
import { t } from '../i18n';
import { tb } from '../i18n/backend';
import { useConnectionsStore } from '../stores/connections';
import { useServerJobsStore } from '../stores/serverJobs';
import { buildManagement, type ManagementNode } from './managementTree';

export type { JobState, ManagementNode } from './managementTree';

// "Administración" (docs/server-jobs.md): the explorer's node of each
// connection whose engine has jobs. managementTree.ts shapes it; this
// reads the server-jobs store for it. The explorer asks the store to read
// when the node opens.

/** The connection's engine has jobs of its own to show. */
export function hasManagement(connectionId: string): boolean {
  const caps = useConnectionsStore().driverOf(connectionId)?.capabilities;
  return !!caps && (!!caps.jobs || !!caps.scheduler);
}

/** The "Administración" node of a connection, or null where its engine has no jobs. */
export function managementNode(c: SavedConnection): ManagementNode | null {
  if (!hasManagement(c.id)) return null;
  const store = useServerJobsStore();
  return buildManagement({
    connectionId: c.id,
    entry: store.entries[c.id],
    scheduler: store.hasScheduler(c.id) ? store.scheduler[c.id] : undefined,
    showSystem: store.showSystem.includes(c.id),
    t, tb,
  });
}
