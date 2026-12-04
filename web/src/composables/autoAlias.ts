// Automatic table aliases in the SQL editor: a table completed after FROM
// or JOIN gets an alias made of the initials of its words (`order_items` →
// `oi`), different from the other names of the statement. Setting
// "Agregar alias automáticamente" (`editor.autoAlias`, on by default).
import { isTableSlot, type QuerySource, type SlotOptions } from './sqlCompletion';
import { reservedAnywhere } from './sqlIdent';

export const AUTO_ALIAS_SETTING = 'editor.autoAlias';

/** Short words an alias must not be: keywords on some engine, besides the
 *  reserved words of any dialect (sqlIdent.reservedAnywhere). */
const RESERVED = new Set('as at by do go if in is of on or to all and any asc end for key not set top use row'.split(' '));

/** The alias for `table` (its last path part): the initials of its words,
 *  split at `_`, `-`, blanks and camelCase, in lower case; `t` before one
 *  that doesn't start with a letter; 2, 3… after one that is taken (any
 *  case) or a keyword. */
export function aliasFor(table: string, taken: ReadonlySet<string>): string {
  const last = table.split('.').pop() ?? table;
  const words = last
    .replace(/(\p{Ll}|\d)(\p{Lu})/gu, '$1 $2')
    .replace(/(\p{Lu}+)(\p{Lu}\p{Ll})/gu, '$1 $2')
    .split(/[\s_-]+/)
    .filter(Boolean);
  let base = words.map((w) => Array.from(w)[0]).join('').toLowerCase();
  if (!/^\p{L}/u.test(base)) base = `t${base}`;
  const used = new Set([...taken].map((t) => t.toLowerCase()));
  const free = (a: string) => !used.has(a) && !RESERVED.has(a) && !reservedAnywhere(a);
  if (free(base)) return base;
  for (let n = 2; ; n++) if (free(`${base}${n}`)) return `${base}${n}`;
}

/** Where a table takes an alias: right after FROM or JOIN, or after a
 *  comma of a FROM list; not after INTO, UPDATE, TABLE or DELETE [TOP (n)
 *  [PERCENT]] FROM. */
export function aliasSlot(before: string): boolean {
  if (/\bdelete\s+(?:top\s*\([^)]*\)\s*(?:percent\s+)?)?from\s+$/i.test(before)) return false;
  if (/\b(?:from|join)\s+$/i.test(before)) return true;
  return /,\s*$/.test(before) && isTableSlot(before);
}

/** Nothing names the table already: the rest of the line after it is empty
 *  or starts a new clause, a list item or the end of a statement. */
export function aliasFits(after: string): boolean {
  return /^\s*(?:$|[,);]|(?:where|join|inner|left|right|full|cross|on|group|order|limit|union|having)\b)/i.test(after);
}

/** Name completion's alias for a table (SlotOptions.alias), while `on()`
 *  (the setting) says so. */
export function autoAlias(on: () => boolean): NonNullable<SlotOptions['alias']> {
  // One completion asks once per table offered, with the same text around:
  // the slot and the taken names are worked out once.
  let lastBefore: string | null = null;
  let lastAfter: string | null = null;
  let fits = false;
  let lastSources: QuerySource[] | null = null;
  let taken = new Set<string>();
  return (table, sources, after, before) => {
    if (!on()) return null;
    if (before !== lastBefore || after !== lastAfter) {
      lastBefore = before;
      lastAfter = after;
      fits = aliasSlot(before) && aliasFits(after);
    }
    if (!fits) return null;
    if (sources !== lastSources) {
      lastSources = sources;
      taken = new Set(sources.map((s) => s.name));
    }
    return aliasFor(table, taken);
  };
}
