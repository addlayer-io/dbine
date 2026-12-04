// JOIN completion from foreign keys in the SQL editor: after
// `JOIN <table> [alias] ON` the whole condition for each key between the
// new table and the ones the query already reads, first in the list; after
// `JOIN` the tables related to them come first (sqlCompletion's
// SlotOptions.joinTables).
import type { Completion } from '@codemirror/autocomplete';
import type { MetaIndex, Relation, TableMeta } from './completionMeta';
import { ID_SOURCE, PATH_SOURCE, splitPath, unquote, type QuerySource, type RelatedTable } from './sqlCompletion';

/** The table a `JOIN … ON` joins, as written, and its alias. */
export interface JoinOn {
  table: string[];
  alias: string | null;
}

const JOIN_ON = new RegExp(String.raw`\bjoin\s+(${PATH_SOURCE})(?:\s+(?:as\s+)?(${ID_SOURCE}))?\s+on\s+$`, 'i');

/** The JOIN whose ON condition starts at the end of `before` (the masked
 *  statement up to the word being typed), or null. */
export function joinOnAt(before: string): JoinOn | null {
  const m = JOIN_ON.exec(before);
  return m ? { table: splitPath(m[1]), alias: m[2] ? unquote(m[2]) : null } : null;
}

/** One option per foreign key between the joined table and each table the
 *  query already reads (`sources`, not the joined one): the columns paired
 *  with `=` and ANDed in the key's order, the joined table's side first,
 *  each side qualified by its alias, else its table's name. `detail` names
 *  the key (`joined`: the joined table). */
export function onConditions(
  on: JoinOn,
  sources: readonly QuerySource[],
  meta: MetaIndex,
  ident: (name: string) => string,
  detail: (fk: Relation, joined: TableMeta) => string,
): Completion[] {
  const joined = meta.table(on.table);
  if (!joined) return [];
  const name = ident;
  const mine = on.alias ?? on.table[on.table.length - 1];
  const relations = meta.relations(on.table);
  const out: Completion[] = [];
  const seen = new Set<string>();
  for (const s of sources) {
    if (!s.path || s.name.toLowerCase() === mine.toLowerCase()) continue;
    const other = meta.table(s.path);
    if (!other) continue;
    for (const r of relations) {
      if (r.other !== other) continue;
      const label = r.columns.map((c, i) => `${name(mine)}.${name(c)} = ${name(s.name)}.${name(r.otherColumns[i])}`).join(' AND ');
      if (seen.has(label)) continue;
      seen.add(label);
      out.push({ label, type: 'text', boost: 99, apply: label, detail: detail(r, joined) });
    }
  }
  return out;
}

/** The tables related by a foreign key to those the query reads, each
 *  once; `detail` gets the name of the query's table it relates to. Each
 *  goes with its schema where the query writes the table it relates to
 *  with one, or where it lives in another schema than that table. */
export function relatedTables(sources: readonly QuerySource[], meta: MetaIndex, detail: (table: string) => string): RelatedTable[] {
  const out: RelatedTable[] = [];
  const seen = new Set<TableMeta>();
  for (const s of sources) {
    if (!s.path) continue;
    const t = meta.table(s.path);
    if (!t) continue;
    for (const r of meta.relations(s.path)) {
      if (seen.has(r.other)) continue;
      seen.add(r.other);
      const schema = r.other.schema ?? '';
      const qualified = !!schema && (s.path.length > 1 || schema.toLowerCase() !== (t.schema ?? '').toLowerCase());
      out.push({ path: qualified ? [schema, r.other.name] : [r.other.name], label: r.other.name, detail: detail(t.name) });
    }
  }
  return out;
}
