// `*` expansion in the SQL editor (CodeEditor.vue): Tab on a `*` or `t.*`
// of a select list, the "Expandir columnas" completion item and the quick
// fix of the `select-star` lint warning replace it with the columns of what
// the query reads. Only a star that is a select-list item: never the one of
// `count(*)` or a product.
import type { Action, Diagnostic } from '@codemirror/lint';
import { maskSql, parentsAt, sourcesInMasked, statementAt, type NameNode } from './sqlCompletion';

/** A `*` or `t.*` select item: `from`/`to` cover the qualifier too. */
export interface StarSite {
  from: number;
  to: number;
  /** `t` of `t.*` (the last part of `s.t.*`), unquoted. */
  qualifier: string | null;
}

/** The change, or the tables whose columns must be loaded first. */
export type StarAnswer = { from: number; to: number; insert: string } | { needColumns: string[][] } | null;

/** `SELECT`, `SELECT DISTINCT`, `SELECT ALL`, `SELECT DISTINCT ON (…)`,
 *  `SELECT TOP 10`, `SELECT TOP (10) PERCENT WITH TIES`: the first item
 *  starts here. */
const SELECT_HEAD = /\bselect(?:\s+(?:distinct(?:\s+on\s*\([^()]*\))?|all))?(?:\s+top\s*(?:\d+|\([^()]*\))(?:\s+percent)?(?:\s+with\s+ties)?)?\s*$/i;
const CLAUSE = /\(|\)|\b(select|from|where|join|on|group|order|by|having|limit|set|values|into|union|except|intersect|returning|window|qualify)\b/gi;

/** The text before an item starts a select-list item: right after the
 *  SELECT head or after a comma of the select list itself (not of a call). */
function startsSelectItem(before: string): boolean {
  if (SELECT_HEAD.test(before)) return true;
  if (!/,\s*$/.test(before)) return false;
  const outer: string[] = [];
  let clause = '';
  const re = new RegExp(CLAUSE);
  for (let m = re.exec(before); m; m = re.exec(before)) {
    if (m[0] === '(') { outer.push(clause); clause = ''; } else if (m[0] === ')') clause = outer.pop() ?? '';
    else clause = m[1].toLowerCase();
  }
  return clause === 'select';
}

function siteFrom(masked: string, star: number): StarSite | null {
  const stmt = statementAt(masked, star);
  const head = masked.slice(stmt.from, star);
  const { parents, from } = parentsAt(head);
  const start = stmt.from + from;
  if (!startsSelectItem(masked.slice(stmt.from, start))) return null;
  const after = masked.slice(star + 1, stmt.to);
  if (!/^(?:\s|,|$)/.test(after) && !/^from\b/i.test(after)) return null;
  return { from: start, to: star + 1, qualifier: parents.length ? parents[parents.length - 1] : null };
}

/** The star select item at `pos` (just before or just after it) of
 *  `masked` (maskSql: a `*` in a comment or a string is blank there). */
export function starAt(masked: string, pos: number): StarSite | null {
  for (const i of [pos - 1, pos]) {
    if (masked[i] !== '*') continue;
    const site = siteFrom(masked, i);
    if (site) return site;
  }
  return null;
}

/** What the star at `pos` expands to: the columns of every source (of the
 *  qualified one for `t.*`), qualified by the source's name only when the
 *  query reads more than one. `ident` writes a name as the dialect reads it
 *  (sqlIdent.writeIdent). Null when there is no star select item there or
 *  nothing to put in its place. */
export function expandStar(doc: string, pos: number, tree: NameNode, ident: (name: string) => string, dialect = ''): StarAnswer {
  return expandStarMasked(maskSql(doc, dialect), pos, tree, ident);
}

/** expandStar over the document already masked (maskSql). */
export function expandStarMasked(masked: string, pos: number, tree: NameNode, ident: (name: string) => string): StarAnswer {
  const site = starAt(masked, pos);
  if (!site) return null;
  const sources = sourcesInMasked(masked, site.from, tree);
  const wanted = site.qualifier?.toLowerCase();
  const picked = wanted ? sources.filter((s) => s.name.toLowerCase() === wanted) : sources;
  if (!picked.length) return null;
  const missing = picked.filter((s) => s.path && !s.columns.length).map((s) => s.path!);
  if (missing.length) return { needColumns: missing };
  const name = ident;
  const many = sources.length > 1;
  // A source with a column that has no name (`total * 2`) keeps its own
  // star: listing the others would lose that one. Alone, nothing changes.
  if (picked.some((s) => s.partial) && (!many || wanted)) return null;
  const items = picked.flatMap((s) => (s.partial ? [`${name(s.name)}.*`] : s.columns.map((c) => (many ? `${name(s.name)}.${name(c)}` : name(c)))));
  return items.length ? { from: site.from, to: site.to, insert: items.join(', ') } : null;
}

/** The `select-star` warnings with the expansion as their action (`name`),
 *  where `expandAt` has one; applying it recomputes it at the warning's
 *  current position. */
export function withStarActions(
  diags: readonly Diagnostic[],
  expandAt: (pos: number) => { from: number; to: number; insert: string } | null,
  name: string,
): Diagnostic[] {
  return diags.map((d) => {
    if (d.source !== 'select-star' || !expandAt(d.from)) return d;
    const action: Action = {
      name,
      apply: (view, from) => {
        const change = expandAt(from);
        if (change) view.dispatch({ changes: change });
      },
    };
    return { ...d, actions: [...(d.actions ?? []), action] };
  });
}
