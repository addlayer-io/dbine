import type { Cell, StatementResult } from './types';

// The rows of an `execute_query` run, put back together from its `rows`
// channel (src-tauri/src/commands/query_rows.rs). The backend sends each
// result's rows once, in order, in batches of ~256 KiB: never inside an
// event (whose payload the webview evaluates as a script literal) and never
// again in the response, whose results come without rows.

/** One message of the channel: rows of the run's result `result` (its
 *  index in the outcome's `results`), after the ones it already has.
 *  `reset`: drop what it had first (the backend sends it again). */
export interface RowBatch {
  result: number;
  rows: Cell[][];
  reset?: boolean;
}

/** Where a batch of result `result` goes: `rows` itself, or a live view of
 *  that same array (a reactive one, so what shows it updates). */
export type RowsTarget = (result: number, rows: Cell[][]) => Cell[][];

/** Rows pushed per call: spreading a whole batch stays within the engine's
 *  argument limits. */
const PUSH = 4096;

export class ResultRows {
  private readonly parts = new Map<number, Cell[][]>();
  private received = 0;
  private wanted = Infinity;
  private done: (() => void) | null = null;
  private readonly target: RowsTarget;

  constructor(target: RowsTarget = (_, rows) => rows) {
    this.target = target;
  }

  /** Result `result`'s rows so far: the same array keeps growing as its
   *  batches arrive. */
  rows(result: number): Cell[][] {
    let rows = this.parts.get(result);
    if (!rows) this.parts.set(result, (rows = []));
    return rows;
  }

  /** A channel message, in the order sent. */
  add(m: RowBatch): void {
    const into = this.target(m.result, this.rows(m.result));
    if (m.reset) into.length = 0;
    for (let k = 0; k < m.rows.length; k += PUSH) {
      into.push(...(m.rows.length <= PUSH ? m.rows : m.rows.slice(k, k + PUSH)));
    }
    this.received++;
    if (this.received >= this.wanted) this.done?.();
  }

  /** Resolves once `count` messages arrived (the response's `row_batches`:
   *  it can come back before the last batches). */
  complete(count: number): Promise<void> {
    this.wanted = count;
    if (this.received >= count) return Promise.resolve();
    return new Promise((resolve) => { this.done = resolve; });
  }

  /** The response's results get their rows back. */
  fill(results: StatementResult[]): void {
    results.forEach((r, i) => {
      const rows = this.parts.get(i);
      if (rows) r.rows = rows;
    });
  }
}
