// The stack of recently closed tabs ("Reabrir la pestaña cerrada", ⌘⇧T):
// the last CLOSED_MAX of a window, newest last, saved with its tabs. Only
// tabs that can come back as they were are kept: a saved query (its text is
// in the state store), a project's file, a notebook saved to a file and an
// object's tab. An untitled notebook's draft goes when it closes, so it
// can't come back.
//
// Pure functions with no imports, so `node --test` runs them
// (closedTabs.test.mjs).

export const CLOSED_MAX = 20;

/** The fields of a tab the stack looks at (the tabs store's `Tab` fits). */
export interface ClosedLike {
  id: string;
  kind: string;
  connectionId: string;
  database: string;
  preview: boolean;
  pinned?: boolean;
  group?: string;
  queryId?: string;
  projectId?: string;
  path?: string;
  projectPath?: string;
  untitled?: number;
  object?: { kind: string; schema: string | null; name: string } | null;
}

const isStr = (x: unknown): x is string => typeof x === 'string';

/** What the tab opens: two entries with the same key are the same thing. */
export function closedKey(t: ClosedLike): string {
  switch (t.kind) {
    case 'query': return `query:${t.queryId}`;
    case 'file': return `file:${t.projectId}:${t.path}`;
    case 'notebook': return t.path ? `notebook:${t.path}` : `notebook:${t.projectId}:${t.projectPath}`;
    case 'object': {
      const o = t.object;
      return `object:${t.connectionId}|${t.database}|${o?.kind}|${o?.schema ?? ''}|${o?.name}`;
    }
    // Other tabs never come back: their key is their own.
    default: return `${t.kind}:${t.id}`;
  }
}

/** Whether a closed tab can come back: what it opens is still named. */
function reopenable(t: ClosedLike): boolean {
  switch (t.kind) {
    case 'query': return isStr(t.queryId);
    case 'file': return isStr(t.projectId) && isStr(t.path);
    case 'notebook': return !t.untitled && (isStr(t.path) ? !!t.path : isStr(t.projectId) && isStr(t.projectPath));
    case 'object': return !!t.object && isStr(t.object.kind) && isStr(t.object.name);
    default: return false;
  }
}

/** The entry kept for a closed tab: a copy out of any editor group, never a
 *  preview; null for a tab that can't come back. */
export function closedEntry<T extends ClosedLike>(t: T): T | null {
  if (!reopenable(t)) return null;
  const copy = { ...t, preview: false };
  delete copy.group;
  return copy;
}

/** The stack after `closed` (in that order) closed: newest last, one entry
 *  per thing (an older one goes), the last CLOSED_MAX. */
export function pushClosed<T extends ClosedLike>(stack: T[], closed: T[]): T[] {
  let out = [...stack];
  for (const t of closed) {
    const e = closedEntry(t);
    if (!e) continue;
    const key = closedKey(e);
    out = out.filter((x) => closedKey(x) !== key);
    out.push(e);
  }
  return out.slice(-CLOSED_MAX);
}

/** The newest entry that isn't open (`isOpen` by key), and the stack
 *  without it; open entries above it go too. */
export function takeClosed<T extends ClosedLike>(stack: T[], isOpen: (key: string) => boolean): { entry: T | null; rest: T[] } {
  const rest = [...stack];
  while (rest.length) {
    const entry = rest.pop()!;
    if (!isOpen(closedKey(entry))) return { entry, rest };
  }
  return { entry: null, rest };
}

/** What reopening asks: whether each thing a closed tab opens is still there. */
export interface Lookups {
  connection(id: string): boolean;
  query(id: string): Promise<boolean>;
  project(id: string): boolean;
  /** A project's file, by its path in the project. */
  projectFile(projectId: string, path: string): Promise<boolean>;
  /** A file outside the projects (a standalone notebook), by its absolute path. */
  file(path: string): Promise<boolean>;
  object(connectionId: string, database: string, o: { kind: string; schema: string | null; name: string }): Promise<boolean>;
}

/** Whether what a closed tab opens is still there: its connection and saved
 *  query, its project and file, its notebook file, or its object. */
export async function stillThere(t: ClosedLike, x: Lookups): Promise<boolean> {
  switch (t.kind) {
    case 'query': return x.connection(t.connectionId) && isStr(t.queryId) && await x.query(t.queryId);
    case 'file': return isStr(t.projectId) && isStr(t.path) && x.project(t.projectId) && await x.projectFile(t.projectId, t.path);
    case 'notebook':
      if (t.projectId) return isStr(t.projectPath) && x.project(t.projectId) && await x.projectFile(t.projectId, t.projectPath);
      return isStr(t.path) && await x.file(t.path);
    case 'object': return !!t.object && x.connection(t.connectionId) && await x.object(t.connectionId, t.database, t.object);
    default: return false;
  }
}

/** The stack after part of the company's access ended: what `lost(connection,
 *  database)` says of a company connection (`ent-…`) is forgotten, as the open
 *  tabs are (`forgetWhere`). A project's file or notebook stays, without a
 *  base: its text is the user's. */
export function forgetClosedWhere<T extends ClosedLike>(stack: T[], lost: (connectionId: string, database: string) => boolean): T[] {
  const mine = (t: T) => t.connectionId.startsWith('ent-') && lost(t.connectionId, t.database ?? '');
  return stack.filter((t) => t.kind === 'file' || t.kind === 'notebook' || !mine(t))
    .map((t) => (t.kind === 'file' || t.kind === 'notebook') && mine(t) ? { ...t, connectionId: '', database: '' } : t);
}

/** The saved stack, whatever was saved: entries that aren't tabs or can't
 *  come back are left out. */
export function restoreClosed(saved: unknown): ClosedLike[] {
  if (!Array.isArray(saved)) return [];
  const ok = saved.filter((x): x is ClosedLike => !!x && typeof x === 'object'
    && isStr(x.id) && isStr(x.kind) && isStr(x.connectionId) && isStr(x.database));
  return pushClosed([], ok);
}
