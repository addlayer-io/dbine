import type { DiagramLayout, DiagramRef, DiagramView, SavedDiagram } from '../api/savedDiagrams';

// A saved ER diagram's layout document (docs/er-diagram.md): the tables it
// shows, the cards' positions, the zoom and a note per table. Reading never
// throws: a damaged or older document gives what can be kept, and the whole
// database when nothing can. No Vue or Tauri imports, so `node --test` loads
// it (diagramLayout.test.mjs).

export type Pos = { x: number; y: number };

/** A table's key on the canvas (DatabaseDiagram's): schema and name. */
export function keyOf(schema: string | null, name: string): string {
  return `${schema ?? ''}\u0001${name}`;
}

/** The table a key names (no schema: null). */
export function refOf(key: string): DiagramRef {
  const i = key.indexOf('\u0001');
  const schema = key.slice(0, i);
  return { schema: schema === '' ? null : schema, name: key.slice(i + 1) };
}

export function emptyLayout(): DiagramLayout {
  return { version: 1, tables: null, positions: [], view: null, notes: [] };
}

/** The zoom range of the diagram's canvas. */
const MIN_K = 0.05;
const MAX_K = 2.5;

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const finite = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

/** A table reference as stored, or null when it isn't one. */
function readRef(v: unknown): DiagramRef | null {
  if (!isObject(v)) return null;
  const { schema, name } = v;
  if (typeof name !== 'string' || !name) return null;
  if (schema !== null && typeof schema !== 'string') return null;
  return { schema, name };
}

/** The layout a saved diagram keeps, from whatever was stored. */
export function readLayout(raw: unknown): DiagramLayout {
  const out = emptyLayout();
  if (!isObject(raw)) return out;
  if (Array.isArray(raw.tables)) {
    const seen = new Set<string>();
    const tables: DiagramRef[] = [];
    for (const r of raw.tables.map(readRef)) {
      if (!r || seen.has(keyOf(r.schema, r.name))) continue;
      seen.add(keyOf(r.schema, r.name));
      tables.push(r);
    }
    out.tables = tables;
  }
  if (Array.isArray(raw.positions)) {
    const at = new Map<string, DiagramLayout['positions'][number]>();
    for (const p of raw.positions) {
      const r = readRef(p);
      if (!r || !isObject(p) || !finite(p.x) || !finite(p.y)) continue;
      at.set(keyOf(r.schema, r.name), { ...r, x: Math.round(p.x), y: Math.round(p.y) });
    }
    out.positions = [...at.values()];
  }
  const v = raw.view;
  if (isObject(v) && finite(v.k) && finite(v.x) && finite(v.y)) {
    out.view = { k: Math.min(MAX_K, Math.max(MIN_K, v.k)), x: v.x, y: v.y } satisfies DiagramView;
  }
  if (Array.isArray(raw.notes)) {
    const notes = new Map<string, DiagramLayout['notes'][number]>();
    for (const n of raw.notes) {
      const r = readRef(n);
      if (!r || !isObject(n) || typeof n.text !== 'string' || !n.text.trim()) continue;
      notes.set(keyOf(r.schema, r.name), { ...r, text: n.text });
    }
    out.notes = [...notes.values()];
  }
  return out;
}

export function positionMap(l: DiagramLayout): Record<string, Pos> {
  return Object.fromEntries(l.positions.map((p) => [keyOf(p.schema, p.name), { x: p.x, y: p.y }]));
}

/** Positions as the document keeps them, sorted by table key. */
export function positionList(m: Record<string, Pos>): DiagramLayout['positions'] {
  return Object.keys(m).sort().map((k) => ({ ...refOf(k), x: m[k].x, y: m[k].y }));
}

export function noteMap(l: DiagramLayout): Record<string, string> {
  return Object.fromEntries(l.notes.map((n) => [keyOf(n.schema, n.name), n.text]));
}

/** Notes as the document keeps them: blank ones left out, sorted by table key. */
export function noteList(m: Record<string, string>): DiagramLayout['notes'] {
  return Object.keys(m).sort().filter((k) => m[k].trim()).map((k) => ({ ...refOf(k), text: m[k] }));
}

/** `base`, or "base 2", "base 3"…: the first one not in `taken` (case-insensitive). */
export function uniqueName(taken: string[], base: string): string {
  const used = new Set(taken.map((n) => n.toLowerCase()));
  if (!used.has(base.toLowerCase())) return base;
  let n = 2;
  while (used.has(`${base} ${n}`.toLowerCase())) n++;
  return `${base} ${n}`;
}

/** A card already on the canvas: its top-left corner and size. */
export interface Placed { x: number; y: number; w: number; h: number }

/** Gap between placed cards, and the width a row of new cards may take. */
const GAP = 32;
const ROW_WIDTH = 2400;

/** Positions for cards that have none, in input order: from `at` when given, else under everything
 *  placed (left edge of the placed cards, 90 below their bottom), else at 0,0; 32 apart; a new row
 *  when a card would end past start.x + 2400 (the row's tallest card + 32 lower). Rounded. */
export function placeNew(placed: Placed[], boxes: { key: string; w: number; h: number }[], at?: Pos | null): Record<string, Pos> {
  let start: Pos = { x: 0, y: 0 };
  if (at) start = { x: at.x, y: at.y };
  else if (placed.length) {
    start = { x: Math.min(...placed.map((p) => p.x)), y: Math.max(...placed.map((p) => p.y + p.h)) + 90 };
  }
  const out: Record<string, Pos> = {};
  let x = start.x;
  let y = start.y;
  let rowH = 0;
  for (const b of boxes) {
    if (x > start.x && x + b.w > start.x + ROW_WIDTH) {
      x = start.x;
      y += rowH + GAP;
      rowH = 0;
    }
    out[b.key] = { x: Math.round(x), y: Math.round(y) };
    x += b.w + GAP;
    rowH = Math.max(rowH, b.h);
  }
  return out;
}

/** The tables a diagram shows: all with `refs` null, else those named (schema and name exactly), in `tables` order. */
export function visibleTables<T extends DiagramRef>(tables: T[], refs: DiagramRef[] | null): T[] {
  if (!refs) return tables;
  const named = new Set(refs.map((r) => keyOf(r.schema, r.name)));
  return tables.filter((t) => named.has(keyOf(t.schema, t.name)));
}

/** The positions to keep: the stored ones updated with what the canvas reports (it reports only
 *  the cards it shows), without the tables `known` no longer has (gone from the database and
 *  from the pending edits). A hidden card keeps its place for when it shows again. */
export function mergePositions(saved: Record<string, Pos>, shown: Record<string, Pos>, known: ReadonlySet<string>): Record<string, Pos> {
  const out: Record<string, Pos> = {};
  for (const [k, p] of Object.entries({ ...saved, ...shown })) if (known.has(k)) out[k] = p;
  return out;
}

/** Whether a saved diagram, as stored now, was changed elsewhere (another window or device): a
 *  date other than the one this tab saved or read, and a layout other than the one it has. */
export function changedElsewhere(seenUpdatedAt: string, stored: SavedDiagram, current: DiagramLayout): boolean {
  if (stored.updated_at === seenUpdatedAt) return false;
  return JSON.stringify(readLayout(stored.layout)) !== JSON.stringify(readLayout(current));
}
