import { reactive } from 'vue';
import type { ObjectRef, VectorSearchScript } from '../api/types';

// The vector searches DBine opened in a query ("Buscar similares", the
// search panel): what each one asked, so its result shows the search's
// statistics, and the last result per table, so the next search can be
// compared with it. Kept for the session only, by the query's text (a query
// edited afterwards is no longer that search).

export interface SearchRun {
  connectionId: string;
  database: string;
  table: ObjectRef;
  column: string;
  k: number;
  scoreColumn: string;
  higherIsCloser: boolean;
  /** The query vector, when the search had one (not a text the server embeds). */
  vector: number[] | null;
  /** What the user sees as the search: "Similares a fila 3", "texto: zapatillas"… */
  label: string;
  /** Keywords were fused with the vector (hybrid search): the score ranks
   *  the fusion, it isn't a similarity or a distance. */
  hybrid?: boolean;
}

/** One search's results as a comparison needs them. */
export interface SearchResultIds {
  label: string;
  ids: string[];
  scores: (number | null)[];
}

const runs = new Map<string, SearchRun>();
/** Per table and column: the last two different results. */
const kept = reactive(new Map<string, { prev: SearchResultIds | null; cur: SearchResultIds }>());

const textKey = (sql: string) => sql.trim();
const tableKey = (r: Pick<SearchRun, 'connectionId' | 'database' | 'table' | 'column'>) =>
  [r.connectionId, r.database, r.table.schema ?? '', r.table.name, r.column].join('\u0001');
const same = (a: SearchResultIds, b: SearchResultIds) => a.label === b.label && a.ids.join('\u0001') === b.ids.join('\u0001');

/** Remember a search about to run as `script`. */
export function rememberSearch(script: VectorSearchScript, run: Omit<SearchRun, 'scoreColumn' | 'higherIsCloser'>) {
  runs.set(textKey(script.text), { ...run, scoreColumn: script.score_column, higherIsCloser: script.higher_is_closer });
}

/** The search a query's text ran, if DBine wrote it. */
export function searchOf(sql: string | null | undefined): SearchRun | null {
  return sql ? runs.get(textKey(sql)) ?? null : null;
}

/** Keep `results` as the latest search over its table and column. */
export function keepResults(run: SearchRun, results: SearchResultIds) {
  const k = tableKey(run);
  const k0 = kept.get(k);
  if (!k0) kept.set(k, { prev: null, cur: results });
  else if (!same(k0.cur, results)) kept.set(k, { prev: k0.cur, cur: results });
}

/** The search before `current` over the same table and column, if any. */
export function previousResults(run: SearchRun, current: SearchResultIds): SearchResultIds | null {
  const k0 = kept.get(tableKey(run));
  if (!k0) return null;
  return same(k0.cur, current) ? k0.prev : k0.cur;
}
