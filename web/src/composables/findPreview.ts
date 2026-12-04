// Find in files (FindInFilesSidebar.vue): a hit's preview split around its
// match, and where in the editor a hit lands. The backend counts columns
// and offsets in UTF-16 units, as JavaScript strings and CodeMirror do.
// No imports, so `node --test` runs it (findPreview.test.mjs).

/** A place to select in an editor: 1-based line and column, `length` units. */
export interface EditorSpot {
  line: number;
  column: number;
  length: number;
}

const clamp = (n: number, lo: number, hi: number) => Math.min(Math.max(n, lo), hi);

/** The preview before, at and after its match (the match cut to the preview). */
export function previewParts(h: { preview: string; preview_at: number; length: number }): [string, string, string] {
  const p = h.preview;
  const at = clamp(h.preview_at, 0, p.length);
  const end = clamp(at + h.length, at, p.length);
  return [p.slice(0, at), p.slice(at, end), p.slice(end)];
}

/** The selection for a spot on the line that starts at `lineFrom` and is
 *  `lineLength` long: both ends kept inside the line (the text may have
 *  changed since the search). */
export function spotRange(lineFrom: number, lineLength: number, column: number, length: number): { anchor: number; head: number } {
  const start = clamp(column - 1, 0, lineLength);
  return { anchor: lineFrom + start, head: lineFrom + clamp(start + Math.max(0, length), start, lineLength) };
}
