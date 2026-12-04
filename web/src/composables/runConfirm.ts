// The editor's run confirmation (docs/script-execution.md): the rows of the
// dialog for what `execute_query` asked about, and when a run asks about
// changes on production. No Vue or Tauri imports, so node:test can load it.
import type { ConfirmItem } from '../api/types';
import type { SyncConfirmItem } from '../api/compare';

/** Why a destructive statement asks on every connection. */
export type ConfirmReason = 'noWhere' | 'drop' | 'truncate' | null;

export interface ConfirmRow {
  /** Its line in the editor. */
  line: number;
  /** The statement's first line, cut at 160 characters. */
  text: string;
  /** It goes on after that line. */
  more: boolean;
  keyword: string;
  destructive: boolean;
  reason: ConfirmReason;
}

/** The i18n key of each reason. */
export const REASON_KEYS = {
  noWhere: 'query:confirmRun.reasonNoWhere',
  drop: 'query:confirmRun.reasonDrop',
  truncate: 'query:confirmRun.reasonTruncate',
} as const;

const MAX_TEXT = 160;

function reasonOf(keyword: string): ConfirmReason {
  switch (keyword.toUpperCase()) {
    case 'UPDATE':
    case 'DELETE':
      return 'noWhere';
    case 'DROP':
      return 'drop';
    case 'TRUNCATE':
      return 'truncate';
    default:
      return null;
  }
}

/** The dialog's rows: `items` are UTF-16 offsets into `script`, the text
 *  sent; `lineOffset` is the editor line before its first one (a selection
 *  or a statement run alone), `null` when it is the whole editor. */
export function confirmRows(script: string, items: ConfirmItem[], lineOffset: number | null): ConfirmRow[] {
  return items.map((i) => {
    const stmt = script.slice(i.start, i.end).trim();
    const nl = stmt.indexOf('\n');
    let text = (nl < 0 ? stmt : stmt.slice(0, nl)).trimEnd();
    if (text.length > MAX_TEXT) text = `${text.slice(0, MAX_TEXT)}…`;
    return {
      line: i.line + (lineOffset ?? 0),
      text,
      more: nl >= 0,
      keyword: i.keyword,
      destructive: i.destructive,
      reason: i.destructive ? reasonOf(i.keyword) : null,
    };
  });
}

/** Whether a run asks the backend for what it changes (`confirm_changes`):
 *  on production, unless "No volver a preguntar en esta pestaña" quieted the
 *  tab or the project environment's own confirmation already asked. */
export function asksChanges(o: { prod: boolean; quiet: boolean; envAsked: boolean }): boolean {
  return o.prod && !o.quiet && !o.envAsked;
}

/** "No volver a preguntar en esta pestaña" holds for one tab on one
 *  connection and database: moving the tab elsewhere asks again. */
export function quietKey(tabId: string, connectionId: string, database: string): string {
  return `${tabId}\u0000${connectionId}\u0000${database}`;
}

/** Whether an answer keeps the tab quiet: only a production question
 *  answered with Run (never Cancel or Esc) and the box ticked. */
export function keepsQuiet(mode: 'destructive' | 'production', ok: boolean, quiet: boolean): boolean {
  return mode === 'production' && ok && quiet;
}

/** A tab closed: its quiet keys go with it. */
export function forgetQuiet(quiet: Set<string>, tabId: string): void {
  const prefix = `${tabId}\u0000`;
  for (const k of [...quiet]) if (k.startsWith(prefix)) quiet.delete(k);
}

/** A schema sync's statements as one script: each on its own lines, with the
 *  engine's batch separator (`GO`) between them, or a blank line. */
export function joinStatements(statements: string[], sep: string): string {
  return statements.join(sep ? `\n${sep}\n` : '\n\n');
}

/** A production sync's statements to confirm (`schema_sync_run`'s
 *  `needs_confirmation`) as the dialog's items: UTF-16 offsets and 1-based
 *  lines in `joinStatements(statements, sep)`. */
export function syncConfirmItems(statements: string[], sep: string, items: SyncConfirmItem[]): ConfirmItem[] {
  const glue = sep ? `\n${sep}\n` : '\n\n';
  const glueLines = glue.split('\n').length - 1;
  const starts: { start: number; line: number }[] = [];
  let at = 0;
  let line = 1;
  for (const st of statements) {
    starts.push({ start: at, line });
    at += st.length + glue.length;
    line += st.split('\n').length - 1 + glueLines;
  }
  return items
    .filter((i) => i.index >= 0 && i.index < statements.length)
    .map((i) => ({
      keyword: i.keyword,
      start: starts[i.index].start,
      end: starts[i.index].start + statements[i.index].length,
      line: starts[i.index].line,
      destructive: i.destructive,
    }));
}

/** How a schema sync's answer reads: production asked first and nothing ran
 *  (`confirm`), a statement failed (`failed`), or it went through (`done`).
 *  Never `done` while there's something to confirm. */
export function syncRunOutcome(r: { failed: [number, string] | null; needs_confirmation?: SyncConfirmItem[] }): 'confirm' | 'failed' | 'done' {
  if (r.needs_confirmation?.length) return 'confirm';
  return r.failed ? 'failed' : 'done';
}
