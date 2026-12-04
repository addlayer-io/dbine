// The production tag set, as the backend defines it (dbine_core::production,
// read once at startup through `production_tags`). No Vue or Tauri imports, so
// node:test can load it.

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
