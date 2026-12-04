// Column lists in the SQL editor: `INSERT INTO t ‸` offers
// `(a, b) VALUES (…)` and `UPDATE t SET ‸` offers `a = …, b = …`, with the
// columns the statement can write (not identity, not computed), as a
// snippet with a field per value.
import type { ColumnMeta, TableMeta } from './completionMeta';
import { ID_SOURCE, PATH_SOURCE, splitPath } from './sqlCompletion';

export interface ColumnListSlot {
  kind: 'insert' | 'update';
  /** The table as written. */
  table: string[];
}

const INSERT_INTO = new RegExp(
  String.raw`\binsert\s+(?:(?:ignore|or\s+\w+|low_priority|delayed|high_priority)\s+)*into\s+(${PATH_SOURCE})\s+$`,
  'i',
);
const UPDATE_SET = new RegExp(String.raw`\bupdate\s+(${PATH_SOURCE})(?:\s+(?:as\s+)?${ID_SOURCE})?\s+set\s+$`, 'i');

/** Whether the caret is right after `INSERT INTO <table> ` or
 *  `UPDATE <table> [alias] SET ` (`before`: the masked text up to it). */
export function columnListAt(before: string): ColumnListSlot | null {
  const ins = INSERT_INTO.exec(before);
  if (ins) return { kind: 'insert', table: splitPath(ins[1]) };
  const upd = UPDATE_SET.exec(before);
  return upd ? { kind: 'update', table: splitPath(upd[1]) } : null;
}

/** The columns a statement writes: not identity, not computed. */
export function writableColumns(t: TableMeta): ColumnMeta[] {
  return t.columns.filter((c) => !c.identity && !c.generated);
}

const bare = (label: string) => /^[a-z_][\w$#]*$/i.test(label);
/** Braces are a snippet's own syntax: escaped. */
const literal = (text: string) => text.replace(/[{}]/g, '\\$&');

/** `(a, b) VALUES (${a}, ${b})`: a field named after each column. */
export function insertSnippet(cols: readonly ColumnMeta[], quote: (label: string) => string): string {
  const names = cols.map((c) => literal(bare(c.name) ? c.name : quote(c.name)));
  return `(${names.join(', ')}) VALUES (${cols.map((c) => `\${${literal(c.name)}}`).join(', ')})`;
}

/** `a = ${}, b = ${}`: an empty field per value. */
export function updateSnippet(cols: readonly ColumnMeta[], quote: (label: string) => string): string {
  return cols.map((c) => `${literal(bare(c.name) ? c.name : quote(c.name))} = \${}`).join(', ');
}
