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

/** A live side as a scheduled step keeps it (`{ connection_id, database, schemas }`). */
export interface StepLive { connection_id: string; database: string; schemas: string[] }

/** A scheduled "Comparar esquemas" step's source: a live one keeps the old
 *  shape (no `type`), so older versions still read it; the others are a
 *  backend side. */
export function stepSource(src: SideSource, live: StepLive): Record<string, unknown> {
  if (src.type === 'live') return { connection_id: live.connection_id, database: live.database, schemas: live.schemas };
  return sideSpec(src, '', '') as unknown as Record<string, unknown>;
}

/** The step's source back as a side (old configs and new ones). */
export function sourceOfStep(cfg: Record<string, unknown> | undefined): SideSource {
  const str = (v: unknown) => (typeof v === 'string' ? v : '');
  switch (cfg?.type) {
    case 'snapshot':
      return { type: 'snapshot', path: str(cfg.path) };
    case 'folder':
      return { type: 'folder', path: str(cfg.path) };
    case 'git':
      return { type: 'git', projectId: str(cfg.project_id), rev: str(cfg.rev), path: str(cfg.path) };
    default:
      return { type: 'live' };
  }
}

/** The company's AI rule for what a comparison read from files (as the
 *  backend's `enterprise::ai_refused_for_files`): `managed`, a file says it
 *  was taken from one of the company's connections; `fileSide`, a side is a
 *  file at all, which counts as the company's while a signed-in profile
 *  forbids the AI (a file's own mark can be edited away). `session`: DBine
 *  Enterprise here. */
export function aiRefusedForFiles(managed: boolean, fileSide: boolean, session: { signedIn: boolean; allowsAi: boolean } | null): boolean {
  const allowed = !!session?.allowsAi;
  const profileForbids = !!session?.signedIn && !session.allowsAi;
  return (managed && !allowed) || (fileSide && profileForbids);
}

/** What the sync script offers while the company's AI rule for files
 *  applies (`aiRefusedForFiles`): copying it stays; opening it as a query
 *  (whose assistant and error fixer would send it on without the file
 *  side's mark) and the AI actions don't. */
export function syncScriptActions(aiFilesRefused: boolean): { copy: boolean; openAsQuery: boolean; ai: boolean } {
  return { copy: true, openAsQuery: !aiFilesRefused, ai: !aiFilesRefused };
}
