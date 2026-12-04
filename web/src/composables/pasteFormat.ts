import type { EditorState } from '@codemirror/state';
import { syntaxTree } from '@codemirror/language';

// Format on paste (setting `editor.format.onPaste`, off by default): which
// pastes the editor may format. A paste that may not stays a plain paste.

/** Longer than this, a paste is pasted as copied (no formatter run on it). */
export const PASTE_FORMAT_MAX = 100_000;

/** Statements every SQL dialect (and CQL) starts with. */
const STATEMENTS = new Set(
  ('select with insert update delete merge create alter drop truncate call values grant revoke begin commit rollback ' +
    'set show explain describe use declare comment analyze').split(' '),
);
const TSQL = 'exec execute print raiserror throw if while waitfor dbcc backup restore bulk open close fetch deallocate return save';
const MYSQL = 'replace handler load optimize repair check flush kill do prepare execute deallocate start savepoint release lock unlock';
const SPARK = 'load msck refresh cache uncache optimize';
/** Each dialect's own statements on top of those. */
const DIALECT_STATEMENTS: Record<string, Set<string>> = Object.fromEntries(
  Object.entries({
    mssql: TSQL,
    sybase: TSQL,
    postgres: 'table copy do vacuum reindex cluster refresh listen notify discard prepare execute reset checkpoint lock start savepoint release',
    redshift: 'copy unload vacuum lock start',
    mysql: MYSQL,
    mariadb: MYSQL,
    tidb: MYSQL,
    singlestore: MYSQL,
    oracle: 'exec execute lock savepoint',
    db2: 'lock savepoint release',
    sqlite: 'pragma attach detach reindex vacuum replace savepoint release',
    duckdb: 'from pivot unpivot summarize install load attach detach pragma copy export import checkpoint',
    snowflake: 'put get list remove copy undrop',
    bigquery: 'export load assert',
    clickhouse: 'optimize system kill exists check',
    hive: SPARK,
    sparksql: SPARK,
    databricks: SPARK,
    trino: 'prepare execute deallocate start',
  }).map(([d, words]) => [d, new Set(words.split(' '))]),
);

/** Whether the text starts, after spaces, parentheses and comments, with a
 *  statement of the dialect: what isn't SQL (a column of IDs, grid rows, an
 *  error message) is pasted as copied. */
export function looksLikeStatement(text: string, dialect = ''): boolean {
  let rest = text;
  for (;;) {
    rest = rest.replace(/^[\s(]+/, '');
    const comment = /^(?:--|\/\/|#)[^\n]*|^\/\*[\s\S]*?(?:\*\/|$)/.exec(rest);
    if (!comment) break;
    rest = rest.slice(comment[0].length);
  }
  const word = /^([a-z]+)(?=[\s(;*]|$)/i.exec(rest)?.[1].toLowerCase();
  return !!word && (STATEMENTS.has(word) || !!DIALECT_STATEMENTS[dialect]?.has(word));
}

/** Text worth formatting: a statement of more than one line, up to the cap. */
export function shouldFormatPaste(text: string, dialect = ''): boolean {
  return text.length <= PASTE_FORMAT_MAX && text.replace(/\s+$/, '').includes('\n') && looksLikeStatement(text, dialect);
}

/** Whether `pos` is inside a string or a comment. Lezer grammars name them
 *  `String`, `LineComment`; stream languages (q, DAX) by their highlighting
 *  tag, `string`, `comment`. */
export function inStringOrComment(state: EditorState, pos: number): boolean {
  return /string|comment/i.test(syntaxTree(state).resolveInner(pos, -1).name);
}

/** Where a formatted paste goes: the one selection, or null (several
 *  cursors, or a paste into a string or a comment: a plain paste). */
export function pasteRange(state: EditorState): { from: number; to: number } | null {
  if (state.selection.ranges.length !== 1) return null;
  const { from, to } = state.selection.main;
  return inStringOrComment(state, from) ? null : { from, to };
}
