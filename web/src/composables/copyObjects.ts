import type { DbObject, ObjectRef } from '../api/types';

interface ObjectStore {
  objects: Record<string, { status: string; items: DbObject[]; error: string | null } | undefined>;
  loadAllObjects(connectionId: string, database: string, force?: boolean): Promise<void>;
}

/** What a copy of the database writes, read from the server now: the list
 *  the explorer holds may predate tables created outside DBine, and a copy
 *  must not leave them out. */
export async function copyObjects(conns: ObjectStore, connectionId: string, database: string, key: string): Promise<ObjectRef[]> {
  await conns.loadAllObjects(connectionId, database, true);
  const failed = conns.objects[key];
  if (failed?.status === 'error') throw new Error(failed.error ?? '');
  return (conns.objects[key]?.items ?? []).map((o) => ({ kind: o.kind, schema: o.schema, name: o.name }));
}
