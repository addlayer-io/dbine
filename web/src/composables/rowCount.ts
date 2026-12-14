// The total of a result cut at the display cap: the
// "5.000+" badge of a read that stopped at the cap, the count on click
// ("contando…"), and "5.000 de N" once counted. Pure, so it's tested
// without a component (rowCount.test.mjs).

/** What the badge reads of a result. */
export interface CountedResult {
  total_rows: number;
  truncated: boolean;
  rows: unknown[];
  /** False: the read stopped at the cap and `total_rows` is only how far
   *  it got. Absent: exact (older payloads). */
  total_exact?: boolean;
}

/** Where a count on click stands, per result. */
export type CountState = { counting: true } | { counted: number };

/** The total is only as far as the read went: the run stopped at the cap
 *  (`total_exact` false), or the driver stopped there itself and reports
 *  only the rows it kept. An exact total never shows a '+', truncated or not. */
export function totalUnknown(r: CountedResult): boolean {
  return r.total_exact === false || (r.truncated && r.total_rows <= r.rows.length);
}

/** Whether a click can count it: a read that stopped at the cap (the only
 *  kind the backend counts). */
export function countable(r: CountedResult): boolean {
  return r.total_exact === false;
}

export interface Badge {
  text: string;
  /** A button: it counts, or (while counting) cancels the count. */
  action: 'count' | 'cancel' | null;
  tip: string | null;
}

type T = (key: string, opts?: Record<string, unknown>) => string;

/** The result sub-tab's count: "5.000+" (a button that counts when `canCount`),
 *  "contando…" (a button that cancels), "5.000 de N" once counted, or the
 *  plain total. */
export function badge(r: CountedResult, state: CountState | null | undefined, canCount: boolean, fmt: (n: number) => string, t: T): Badge {
  if (state && 'counting' in state) return { text: t('results:count.counting'), action: 'cancel', tip: t('results:count.cancel') };
  if (state && 'counted' in state && r.total_exact !== false) {
    return { text: t('results:count.of', { shown: fmt(r.rows.length), total: fmt(r.total_rows) }), action: null, tip: null };
  }
  if (!totalUnknown(r)) return { text: fmt(r.total_rows), action: null, tip: null };
  const can = canCount && countable(r);
  return { text: `${fmt(r.total_rows)}+`, action: can ? 'count' : null, tip: can ? t('results:count.tip') : null };
}
