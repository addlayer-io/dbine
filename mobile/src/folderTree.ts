import type { ConnectionItem, FolderStep } from './api';

// The computer's connection folders on the phone: each connection carries
// its path (outermost first); a level shows its subfolders in the
// explorer's order, then its own connections in the order they came. A
// folder with no connection inside never shows (nothing to do with it on
// the phone). A path is a list of folder ids from the top.

export interface FolderEntry {
  id: string;
  name: string;
  color: string | null;
  /** Connections inside, subfolders included. */
  count: number;
}

export interface Level {
  folders: FolderEntry[];
  connections: ConnectionItem[];
}

const stepsOf = (c: ConnectionItem): FolderStep[] => c.folders ?? [];

/** The connection sits at or under `path`. */
function under(c: ConnectionItem, path: readonly string[]): boolean {
  const steps = stepsOf(c);
  return steps.length >= path.length && path.every((id, i) => steps[i].id === id);
}

/** What the folder at `path` shows. */
export function folderLevel(list: readonly ConnectionItem[], path: readonly string[]): Level {
  const folders = new Map<string, FolderEntry & { order: number }>();
  const connections: ConnectionItem[] = [];
  for (const c of list) {
    if (!under(c, path)) continue;
    const steps = stepsOf(c);
    if (steps.length === path.length) {
      connections.push(c);
      continue;
    }
    const s = steps[path.length];
    const f = folders.get(s.id);
    if (f) f.count++;
    else folders.set(s.id, { id: s.id, name: s.name, color: s.color, order: s.order, count: 1 });
  }
  const sorted = [...folders.values()].sort((a, b) => a.order - b.order);
  return { folders: sorted.map(({ order: _, ...f }) => f), connections };
}

/** The folders on `path`, outermost first (what the header shows). */
export function folderPath(list: readonly ConnectionItem[], path: readonly string[]): FolderStep[] {
  if (!path.length) return [];
  const c = list.find((x) => under(x, path));
  return c ? stepsOf(c).slice(0, path.length) : [];
}

/** The deepest part of `path` that still has connections (after a refresh
 *  moved or removed some). */
export function validPath(list: readonly ConnectionItem[], path: readonly string[]): string[] {
  for (let n = path.length; n > 0; n--) {
    if (list.some((c) => under(c, path.slice(0, n)))) return path.slice(0, n);
  }
  return [];
}

const fold = (s: string) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();

/** Connections in every folder whose name holds `query` (case and accents
 *  ignored), in their order. */
export function searchConnections(list: readonly ConnectionItem[], query: string): ConnectionItem[] {
  const q = fold(query.trim());
  return q ? list.filter((c) => fold(c.name).includes(q)) : [...list];
}

/** Its own color, else its nearest folder's (as in the explorer). */
export function connectionColor(c: ConnectionItem): string | null {
  if (c.color) return c.color;
  const steps = stepsOf(c);
  for (let i = steps.length - 1; i >= 0; i--) if (steps[i].color) return steps[i].color;
  return null;
}

/** Where the phone is, as a history entry: a folder path and whether a
 *  connection is open. Plain data, copied out of Vue's proxies: the
 *  browser refuses to store a proxy (`history.pushState` throws). */
export interface Place {
  path: string[];
  open: boolean;
}
export function historyState(path: readonly string[], open: boolean): Place {
  return { path: [...path], open };
}
