// What each side of "Comparar esquemas" reads (src-tauri/src/commands/compare_sources.rs):
// a live database, a schema snapshot, a scripts folder the generator wrote,
// or either of those at a git revision of a project. Pure: no Vue, no Tauri.
// Tests: compareSides.test.mjs.
import type { Scope, SideSpec } from '../api/compare';

export type SideSource =
  | { type: 'live' }
  | { type: 'snapshot'; path: string }
  | { type: 'folder'; path: string }
  | { type: 'git'; projectId: string; rev: string; path: string };

/** The backend's side. A pick saved before sources existed has none: live. */
export function sideSpec(src: SideSource | undefined, connectionId: string, database: string): SideSpec {
  switch (src?.type) {
    case 'snapshot':
      return { type: 'snapshot', path: src.path };
    case 'folder':
      return { type: 'folder', path: src.path };
    case 'git':
      return { type: 'git', project_id: src.projectId, rev: src.rev.trim() || 'HEAD', path: src.path };
    default:
      return { type: 'live', connection_id: connectionId, database, schemas: [] };
  }
}

/** Only a live side takes changes: a file or a commit is read-only. */
export function writable(src: SideSource | undefined): boolean {
  return !src || src.type === 'live';
}

/** Sync needs at least one side to write into. */
export function canSync(left: SideSource | undefined, right: SideSource | undefined): boolean {
  return writable(left) || writable(right);
}

/** The side names what it reads. */
export function sideReady(src: SideSource | undefined, connectionId: string): boolean {
  switch (src?.type) {
    case 'snapshot':
    case 'folder':
      return !!src.path.trim();
    case 'git':
      return !!src.projectId && !!src.path.trim();
    default:
      return !!connectionId;
  }
}

/** A picked file as a path inside the project (`/`-separated), `null` when
 *  it's outside it. */
export function projectPath(root: string, file: string): string | null {
  const norm = (p: string) => p.replace(/\\/g, '/');
  const r = norm(root).replace(/\/+$/, '');
  const f = norm(file);
  const windows = /^[a-zA-Z]:\//.test(r);
  const same = (a: string, b: string) => (windows ? a.toLowerCase() === b.toLowerCase() : a === b);
  if (!r || f.length <= r.length + 1 || !same(f.slice(0, r.length), r) || f[r.length] !== '/') return null;
  const rel = f.slice(r.length + 1);
  const parts = rel.split('/');
  if (parts.some((p) => p === '' || p === '.' || p === '..')) return null;
  return rel;
}

/** `.md` / `.markdown` → Markdown, anything else → HTML. */
export function reportFormat(path: string): 'html' | 'markdown' {
  return /\.(md|markdown)$/i.test(path) ? 'markdown' : 'html';
}

/** A side filtered to one schema has that scope; no filter, none. */
export function sideScope(schema: string): Scope | null {
  return schema ? { schemas: [schema], kinds: 'all', objects: 'all' } : null;
}

/** A snapshot's default file name: the database, made safe. */
export function snapshotFileName(database: string): string {
  const safe = [...database]
    .map((c) => (c.charCodeAt(0) < 32 || '/\\:*?"<>|'.includes(c) ? '_' : c))
    .join('')
    .trim()
    .replace(/^\.+|\.+$/g, '');
  return `${safe || 'esquema'}.dbine-schema.json`;
}

