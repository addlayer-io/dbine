import type { DriverInfo, FileContent, FsEntry, Language, ProjectStatus, WriteOut } from '../api/types';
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
  /** `uncommitted`: git couldn't take it back (set apart unless included);
   *  `directives`: it has client commands the formatter would lose. */
  reason: 'unsaved' | 'conflict' | 'failed' | 'uncommitted' | 'directives';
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

/** Which files git can take back after formatting: tracked ones with nothing
 *  uncommitted. The rest are `risky`: untracked, ignored (`ignored`), with
 *  changes not committed yet, or every file when git can't say (no
 *  repository, no git, a status cut short). */
export function splitByGit(
  paths: string[],
  status: Pick<ProjectStatus, 'git' | 'is_repo' | 'truncated' | 'changes'> | null,
  ignored: ReadonlySet<string>,
): { safe: string[]; risky: string[] } {
  if (!status || !status.git || !status.is_repo || status.truncated) return { safe: [], risky: [...paths] };
  const changed = new Set(status.changes.map((c) => c.path));
  const safe: string[] = [];
  const risky: string[] = [];
  for (const p of paths) (changed.has(p) || ignored.has(p) ? risky : safe).push(p);
  return { safe, risky };
}

/** MySQL's client `DELIMITER` (the formatter reads `$$` as SQL). */
const DELIMITER_LINE = /^[ \t]*delimiter[ \t]+\S+[ \t]*$/im;
/** A line that is a client's command, not SQL: psql's `\x`, sqlcmd's `:x`,
 *  SQL*Plus's `/`, `@script`, `PROMPT`, `SET SERVEROUTPUT`… */
const CLIENT_LINE = new RegExp(
  [
    String.raw`^\\[a-z!?]`,
    String.raw`^:(?:setvar|r|on\s+error|connect|out|error|exit|quit|reset|listvar|serverlist|xml|perftrace)\b`,
    String.raw`^\/$`,
    String.raw`^@@?(?:[\w./\\-]+\.sql\b.*|[\w./\\-]+)$`,
    String.raw`^(?:prompt|spool|undefine|accept|whenever|rem|remark|pause|host|ttitle|btitle)(?:\s|$)`,
    String.raw`^define\s+\w+\s*=`,
    String.raw`^set\s+(?:serveroutput|echo|feedback|verify|timing|linesize|lines|pagesize|pages|heading|termout|trimspool|trimout|sqlblanklines|define|long|numwidth|colsep|newpage|wrap)\b`,
  ].join('|'),
  'i',
);

/** Whether every client command line of `original` is still a line of its
 *  own in `formatted` (the formatter joins and splits lines it reads as SQL). */
export function keepsClientCommands(original: string, formatted: string): boolean {
  const wanted = original.split(/\r?\n/).map((l) => l.trim()).filter((l) => CLIENT_LINE.test(l));
  if (!wanted.length) return true;
  const left = new Map<string, number>();
  for (const l of formatted.split(/\r?\n/)) left.set(l.trim(), (left.get(l.trim()) ?? 0) + 1);
  return wanted.every((l) => {
    const n = left.get(l) ?? 0;
    left.set(l, n - 1);
    return n > 0;
  });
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
    /** Set apart: git couldn't take it back (`splitByGit`), and the user didn't include it. */
    uncommitted?(path: string): boolean;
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
    await formatOne(path, io, format, opts, summary);
    opts.progress?.(i + 1);
  }
  return summary;
}

async function formatOne(
  path: string,
  io: BulkFormatIo,
  format: (text: string, path: string) => Promise<string>,
  opts: { isUnsaved(path: string): boolean | Promise<boolean>; uncommitted?(path: string): boolean },
  summary: BulkFormatSummary,
): Promise<void> {
  if (await opts.isUnsaved(path)) {
    summary.skipped.push({ path, reason: 'unsaved' });
    return;
  }
  if (opts.uncommitted?.(path)) {
    summary.skipped.push({ path, reason: 'uncommitted' });
    return;
  }
  let file: FileContent;
  try {
    file = await io.readFile(path);
  } catch (e) {
    summary.skipped.push({ path, reason: 'failed', detail: messageOf(e) });
    return;
  }
  if (DELIMITER_LINE.test(file.text)) {
    summary.skipped.push({ path, reason: 'directives' });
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
  if (!keepsClientCommands(file.text, out)) {
    summary.skipped.push({ path, reason: 'directives' });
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
