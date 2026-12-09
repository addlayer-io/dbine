import { lineComment } from './scriptComment';

// A schema sync script as the table designer and the ER diagram show it
// before it runs. No Vue or Tauri imports, so `node --test` loads it
// (syncScriptText.test.mjs).

/** Each warning (already translated) as one `comment ⚠ …` line, a blank line, then the statements
 *  (joined by `\n${sep}\n` when `sep`, else a blank line); no statements: `comment empty`. */
const LINE_BREAK = /\r\n|[\n\r\u2028\u2029\u0085]/;

export function syncScriptText(statements: string[], warnings: string[], comment: string, empty: string, sep?: string): string {
  // Warnings carry server text (names, CHECK expressions). A warning of
  // several lines (a configuration file's XML to paste) stays readable: each
  // of its lines is a comment of its own, so none can end the comment early.
  // Its blank lines are left out: a marker alone is no line comment
  // everywhere (q reads a bare `/` as the start of a block comment, which
  // would hide every statement after it).
  const warn = warnings
    .map((w) => w.split(LINE_BREAK)
      .filter((l, i) => i === 0 || l.trim() !== '')
      .map((l, i) => lineComment(comment, i ? `  ${l}` : `⚠ ${l}`))
      .join('\n'))
    .join('\n');
  const head = warn ? `${warn}\n\n` : '';
  if (!statements.length) return `${head}${comment} ${empty}`;
  return `${head}${statements.join(sep ? `\n${sep}\n` : '\n\n')}`;
}
