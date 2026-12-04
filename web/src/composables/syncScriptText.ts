import { lineComment } from './scriptComment';

// A schema sync script as the table designer and the ER diagram show it
// before it runs. No Vue or Tauri imports, so `node --test` loads it
// (syncScriptText.test.mjs).

/** Each warning (already translated) as one `comment ⚠ …` line, a blank line, then the statements
 *  (joined by `\n${sep}\n` when `sep`, else a blank line); no statements: `comment empty`. */
export function syncScriptText(statements: string[], warnings: string[], comment: string, empty: string, sep?: string): string {
  // Warnings carry server text (names, CHECK expressions): one line each.
  const warn = warnings.map((w) => lineComment(comment, `⚠ ${w}`)).join('\n');
  const head = warn ? `${warn}\n\n` : '';
  if (!statements.length) return `${head}${comment} ${empty}`;
  return `${head}${statements.join(sep ? `\n${sep}\n` : '\n\n')}`;
}
