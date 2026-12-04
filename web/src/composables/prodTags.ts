// The production tag set, as the backend defines it (dbine_core::production,
// read once at startup through `production_tags`). No Vue or Tauri imports, so
// node:test can load it.

let tags = new Set<string>();

/** The backend's list; until it arrives no tag is production. */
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
