// The editor's run confirmation (docs/script-execution.md): the rows of the
// dialog for what `execute_query` asked about, and when a run asks about
// changes on production. No Vue or Tauri imports, so node:test can load it.
import type { ConfirmItem } from '../api/types';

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
