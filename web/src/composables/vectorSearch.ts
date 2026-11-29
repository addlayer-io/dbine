import type { ResultColumn, VectorQuery, VectorSearch, VectorSearchSpec } from '../api/types';
import type { TableSchema } from '../api/schema-types';

// The vector search from a result ("Buscar similares"): which columns can
// search, the query vector a cell holds, the metric its index serves, and
// the request the driver turns into its native query. Only columns the
// driver marks as vectors search (as only they are edited as vectors). No
// runtime imports: tested by vectorSearch.test.mjs.

/** How many results "Buscar similares" asks for (the row itself is
 *  usually the first, at distance 0). */
export const SIMILAR_K = 10;

/** The columns of a result that can search: vector columns, sparse ones only
 *  where the engine searches sparse vectors. Empty without a search. */
export function searchableColumns(columns: ResultColumn[], spec: VectorSearchSpec | null | undefined): number[] {
  if (!spec) return [];
  const out: number[] = [];
  columns.forEach((c, i) => {
    if (c.vector && (!c.vector.sparse || spec.sparse)) out.push(i);
  });
  return out;
}

/** A sparse vector's text as pgvector writes it (`{1:0.5,4:2}/5`, one-based),
 *  as JSON (`{"indices":[0,3],"values":[0.5,2]}`, zero-based) or as Milvus
 *  writes it (`{"0":0.5,"3":2}`, zero-based). */
export function parseSparse(v: unknown): { indices: number[]; values: number[]; dims: number | null } | null {
  if (typeof v !== 'string') return null;
  const text = v.trim();
  const pg = /^\{([^}]*)\}\/(\d+)$/.exec(text);
  if (pg) {
    const indices: number[] = [];
    const values: number[] = [];
    for (const part of pg[1].split(',').filter((p) => p.trim())) {
      const [i, x] = part.split(':').map((s) => Number(s.trim()));
      if (!Number.isInteger(i) || i < 1 || !Number.isFinite(x)) return null;
      indices.push(i - 1);
      values.push(x);
    }
    return indices.length ? { indices, values, dims: Number(pg[2]) } : null;
  }
  try {
    const o = JSON.parse(text);
    const ok = o && Array.isArray(o.indices) && Array.isArray(o.values) && o.indices.length === o.values.length && o.indices.length > 0
      && o.indices.every((i: unknown) => Number.isInteger(i) && (i as number) >= 0) && o.values.every((x: unknown) => typeof x === 'number' && Number.isFinite(x));
    if (ok) return { indices: o.indices, values: o.values, dims: null };
    // Milvus: position → value.
    if (o && typeof o === 'object' && !Array.isArray(o)) {
      const entries = Object.entries(o).map(([k, v]) => [Number(k), v] as const);
      const fine = entries.length > 0 && entries.every(([k, v]) => Number.isInteger(k) && k >= 0 && typeof v === 'number' && Number.isFinite(v));
      if (fine) {
        entries.sort((a, b) => a[0] - b[0]);
        return { indices: entries.map(([k]) => k), values: entries.map(([, v]) => v as number), dims: null };
      }
    }
    return null;
  } catch {
    return null;
  }
}

/** The query vector in a cell of `column`, or null (NULL, not a vector). */
export function cellQuery(column: ResultColumn, cell: unknown): VectorQuery | null {
  const meta = column.vector;
  if (!meta) return null;
  if (meta.sparse) {
    const s = parseSparse(cell);
    return s ? { kind: 'sparse', indices: s.indices, values: s.values, dims: s.dims ?? meta.dims ?? null } : null;
  }
  const values = denseValues(cell);
  return values ? { kind: 'dense', values } : null;
}

/** A dense vector's text (`[1,2.5]`) as numbers; null when it isn't one. */
function denseValues(v: unknown): number[] | null {
  if (typeof v !== 'string' || !v.trim().startsWith('[')) return null;
  try {
    const a = JSON.parse(v);
    return Array.isArray(a) && a.length && a.every((x) => typeof x === 'number' && Number.isFinite(x)) ? a : null;
  } catch {
    return null;
  }
}

/** The metric the column's vector index searches with, when the engine
 *  lets the query choose and offers that one; null: the driver's default. */
export function indexMetric(table: TableSchema | undefined, column: string, spec: VectorSearchSpec): string | null {
  if (!table || !spec.metrics.length) return null;
  const lower = column.toLowerCase();
  for (const ix of table.indexes ?? []) {
    const m = ix.vector?.metric;
    if (m && ix.columns.some((c) => c.toLowerCase() === lower) && spec.metrics.includes(m)) return m;
  }
  return null;
}

/** The column's vector index as the request carries it, or null. */
export function indexHint(table: TableSchema | undefined, column: string): VectorSearch['index'] {
  const lower = column.toLowerCase();
  const ix = (table?.indexes ?? []).find((i) => i.vector && i.columns.some((c) => c.toLowerCase() === lower));
  return ix ? { name: ix.name, metric: ix.vector?.metric ?? null, algorithm: ix.vector?.algorithm ?? null } : null;
}

/** What the table's describe tells a search (its index, columns and their types). */
export function tableHints(table: TableSchema | undefined, column: string): Pick<VectorSearch, 'index' | 'columns' | 'column_types'> {
  const cols = table?.columns ?? [];
  return { index: indexHint(table, column), columns: cols.map((c) => c.name), column_types: cols.map((c) => c.data_type) };
}

/** Fields a hybrid search's keywords can search: text fields and sparse
 *  vectors (by their declared type), never the dense vector searched. */
export function keywordFields(table: TableSchema | undefined, column: string): string[] {
  return (table?.columns ?? [])
    .filter((c) => c.name !== column && /char|text|string|clob|sparse|keyword/i.test(c.data_type))
    .map((c) => c.name);
}

/** "Buscar similares" for a cell's vector. */
export function similarRequest(column: string, query: VectorQuery, metric: string | null, spec: VectorSearchSpec, k = SIMILAR_K): VectorSearch {
  return { column, query, k: spec.max_k ? Math.min(k, spec.max_k) : k, metric };
}
