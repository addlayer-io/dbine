import type { DriverInfo, FileContent, FsEntry, Language, WriteOut } from '../api/types';
import { keepTrailingNewlines } from './formatCode';
import { formatErrorSummary } from './formatError';
import { extFitsDriver, extOf, languageForExt } from './scriptExts';

// "Formatear" on a project's folder or on several of its files: every SQL and
// CQL script under them, formatted one by one with the project's file
// commands (a write that finds the file changed since it was read is
// refused), and a summary of what changed. Undo is by git. The file commands
// come in as `BulkFormatIo` (the app passes `projectsApi`), so this module
// doesn't load Tauri.

/** The scripts it formats: sql-formatter's languages (SQL and CQL). */
export const BULK_FORMAT_EXTS = ['sql', 'psql', 'ksql', 'n1ql', 'cql'];

export interface BulkFormatIo {
  listDir(dir: string): Promise<FsEntry[]>;
  readFile(path: string): Promise<FileContent>;
  writeFile(a: { path: string; text: string; eol: 'lf' | 'crlf'; bom: boolean; expectedHash: string }): Promise<WriteOut>;
}

export interface BulkSkip {
  path: string;
  reason: 'unsaved' | 'conflict' | 'failed';
  detail?: string;
}

export interface BulkFormatSummary {
  changed: string[];
  unchanged: number;
  skipped: BulkSkip[];
  cancelled: boolean;
}

const formattable = (path: string) => BULK_FORMAT_EXTS.includes(extOf(path));

/** The scripts under the picked entries, sorted, each once. A folder is
 *  walked whole, but never into what git ignores or through a symlink; a
 *  file picked by hand counts even when ignored, never when a symlink. */
export async function collectFiles(picked: FsEntry[], listDir: BulkFormatIo['listDir']): Promise<string[]> {
  const out = new Set<string>();
  const walk = async (dir: string): Promise<void> => {
    for (const e of await listDir(dir)) {
      if (e.ignored || e.symlink) continue;
      if (e.is_dir) await walk(e.path);
      else if (formattable(e.path)) out.add(e.path);
    }
  };
  for (const e of picked) {
    if (e.symlink) continue;
    if (e.is_dir) await walk(e.path);
    else if (formattable(e.path)) out.add(e.path);
  }
  return [...out].sort();
}

/** An error's message: a backend `CommandError` arrives as `{ kind, message }`. */
function messageOf(e: unknown): string {
  if (e && typeof e === 'object' && 'message' in e) return String((e as { message: unknown }).message);
  return String(e);
}

/** Format the files one by one. One that can't be (a tab with unsaved
 *  edits, changed on disk meanwhile, unreadable or unparsable) is skipped
 *  with its reason; the rest go on. */
export async function formatFiles(
  paths: string[],
  io: BulkFormatIo,
  format: (text: string, path: string) => Promise<string>,
  opts: {
    /** Unsaved edits to it in a tab of any window: asked right before the file. */
    isUnsaved(path: string): boolean | Promise<boolean>;
    cancelled?(): boolean;
    progress?(done: number): void;
  },
): Promise<BulkFormatSummary> {
  const summary: BulkFormatSummary = { changed: [], unchanged: 0, skipped: [], cancelled: false };
  for (const [i, path] of paths.entries()) {
    if (opts.cancelled?.()) {
      summary.cancelled = true;
      break;
    }
    await formatOne(path, io, format, opts.isUnsaved, summary);
    opts.progress?.(i + 1);
  }
  return summary;
}

async function formatOne(
  path: string,
  io: BulkFormatIo,
  format: (text: string, path: string) => Promise<string>,
  isUnsaved: (path: string) => boolean | Promise<boolean>,
  summary: BulkFormatSummary,
): Promise<void> {
  if (await isUnsaved(path)) {
    summary.skipped.push({ path, reason: 'unsaved' });
    return;
  }
  let file: FileContent;
  try {
    file = await io.readFile(path);
  } catch (e) {
    summary.skipped.push({ path, reason: 'failed', detail: messageOf(e) });
    return;
  }
  let out: string;
  try {
    // Its final newline kept: a second run finds nothing to change.
    out = keepTrailingNewlines(file.text, await format(file.text, path));
  } catch (e) {
    summary.skipped.push({ path, reason: 'failed', detail: formatErrorSummary(messageOf(e)) });
    return;
  }
  if (out === file.text) {
    summary.unchanged++;
    return;
  }
  try {
    const w = await io.writeFile({ path, text: out, eol: file.eol, bom: file.bom, expectedHash: file.hash });
    if (!w.written || w.conflict) summary.skipped.push({ path, reason: 'conflict' });
    else summary.changed.push(path);
  } catch (e) {
    summary.skipped.push({ path, reason: 'failed', detail: messageOf(e) });
  }
}

/** The language and dialect a file formats with, as its tab would: the
 *  project's engine when the extension fits it (`useConnection`: with that
 *  connection's profile), else by its extension. */
export function fileFormatTarget(
  ext: string,
  driver: DriverInfo | undefined,
): { language: Language | undefined; dialect: string; useConnection: boolean } {
  if (driver && extFitsDriver(ext, driver)) return { language: driver.language, dialect: driver.dialect, useConnection: true };
  return { language: languageForExt(ext), dialect: '', useConnection: false };
}
