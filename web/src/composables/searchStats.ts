// Vector search statistics, and the comparison of two searches over the same
// collection: what helps tune a similarity search (metric, top K, filters,
// index parameters) without leaving the result. Pure functions: tested by
// searchStats.test.mjs.

export interface ScoreSummary { min: number; max: number; avg: number; median: number }

export interface QueryVectorSummary {
  dims: number;
  /** L2 norm. */
  norm: number;
  mean: number;
  /** Norm within 1% of 1: cosine and inner product rank alike. */
  normalized: boolean;
}

export interface SearchStats {
  requested: number;
  returned: number;
  timeMs: number | null;
  /** Over the rows that have a score; null when none has. */
  score: ScoreSummary | null;
  /** Distance between the first two scores, in result order: how clearly the
   *  first result wins. */
  gap12: number | null;
  query: QueryVectorSummary | null;
}

const finite = (x: number | null | undefined): x is number => typeof x === 'number' && Number.isFinite(x);

export function summarize(values: number[]): ScoreSummary | null {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = sorted.length >> 1;
  return {
    min: sorted[0],
    max: sorted[sorted.length - 1],
    avg: values.reduce((s, v) => s + v, 0) / values.length,
    median: sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2,
  };
}

export function queryVectorSummary(v: number[] | null | undefined): QueryVectorSummary | null {
  if (!v?.length || !v.every(finite)) return null;
  const norm = Math.sqrt(v.reduce((s, x) => s + x * x, 0));
  return { dims: v.length, norm, mean: v.reduce((s, x) => s + x, 0) / v.length, normalized: Math.abs(norm - 1) < 0.01 };
}

/** `scores` in result order (null where a row has none). */
export function searchStats(scores: (number | null)[], requested: number, timeMs: number | null, query?: number[] | null): SearchStats {
  const present = scores.filter(finite);
  return {
    requested,
    returned: scores.length,
    timeMs: finite(timeMs) ? timeMs : null,
    score: summarize(present),
    gap12: finite(scores[0]) && finite(scores[1]) ? Math.abs(scores[0] - scores[1]) : null,
    query: queryVectorSummary(query),
  };
}

/** One search's results: row ids in result order, with their scores. */
export interface SearchSide { ids: string[]; scores: (number | null)[] }

/** A result in both searches, with its 1-based rank in each. */
export interface RankShift { id: string; a: number; b: number }

export interface SearchDiff {
  overlap: number;
  /** Share of each side's results that the other side also returned, 0–100. */
  overlapPctA: number;
  overlapPctB: number;
  /** Shared results in A's order. */
  shared: RankShift[];
  onlyA: string[];
  onlyB: string[];
  scoreA: ScoreSummary | null;
  scoreB: ScoreSummary | null;
}

/** First rank of each id (a repeated id keeps its best rank). */
function ranks(ids: string[]): Map<string, number> {
  const m = new Map<string, number>();
  ids.forEach((id, i) => { if (!m.has(id)) m.set(id, i + 1); });
  return m;
}

export function compareSearches(a: SearchSide, b: SearchSide): SearchDiff {
  const ra = ranks(a.ids);
  const rb = ranks(b.ids);
  const shared: RankShift[] = [];
  const onlyA: string[] = [];
  for (const [id, rank] of ra) {
    const other = rb.get(id);
    if (other === undefined) onlyA.push(id);
    else shared.push({ id, a: rank, b: other });
  }
  const onlyB = [...rb.keys()].filter((id) => !ra.has(id));
  const pct = (n: number, of: number) => (of ? (n / of) * 100 : 0);
  return {
    overlap: shared.length,
    overlapPctA: pct(shared.length, ra.size),
    overlapPctB: pct(shared.length, rb.size),
    shared,
    onlyA,
    onlyB,
    scoreA: summarize(a.scores.filter(finite)),
    scoreB: summarize(b.scores.filter(finite)),
  };
}
