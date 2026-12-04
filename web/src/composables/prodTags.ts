// The production tag set, as the backend defines it (dbine_core::production,
// read once at startup through `production_tags`), and the project
// environments that make a database production. No Vue or Tauri imports, so
// node:test can load it.

import type { ProjectInfo, SavedConnection } from '../api/types';

/** The tags DBine ships with (dbine_core::production::PRODUCTION_TAGS):
 *  what marks production until the backend's list arrives, or if it never
 *  does. Failing closed keeps the marking and the confirmations. */
const BUILT_IN = ['prod', 'production', 'prd', 'produccion', 'producción'];

let tags = new Set<string>(BUILT_IN);

/** The backend's list (the same set, or a newer one). */
export function setProductionTags(list: string[]): void {
  tags = new Set(list.map((t) => t.trim().toLowerCase()));
}

/** Whether a tag marks production, in any case and with any spacing. */
export function isProdTag(tag: string): boolean {
  return tags.has(tag.trim().toLowerCase());
}

/** The tabs a production database marks (red top border, "PROD" chip): the
 *  editors QueryView renders, a query or a project file. */
export function marksProd(kind: string): boolean {
  return kind === 'query' || kind === 'file';
}

/** Whether `database` of `conn` is bound, in one of `projects`, to an
 *  environment whose `.dbine.json` marks it `confirm_run`. A binding to ''
 *  (and a `database` of '') is the connection's own database; names match
 *  as they are written. The command line decides it the same way
 *  (`commands::projects::production_of`). */
export function prodEnvironment(
  conn: Pick<SavedConnection, 'id' | 'config'>,
  database: string,
  projects: Pick<ProjectInfo, 'binding' | 'manifest'>[],
): boolean {
  const own = conn.config?.database ?? '';
  const db = (d: string) => (d === '' ? own : d);
  return projects.some((p) =>
    Object.entries(p.binding.environments).some(
      ([alias, target]) =>
        target.connection_id === conn.id
        && db(target.database) === db(database)
        && !!p.manifest?.environments.some((e) => e.name === alias && e.confirm_run),
    ),
  );
}
