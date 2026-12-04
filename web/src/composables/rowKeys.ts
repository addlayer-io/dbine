import { toRaw } from 'vue';
import type { Cell } from '../api/types';

// The exact keys a driver gives a result's rows (`StatementResult.row_keys`:
// MongoDB's compound `_id`, which a cell shows as relaxed JSON). They come in
// the rows' arrival order, and the grid rearranges rows in place (a local
// sort replaces them, an applied delete takes one out), while a run cancelled
// at its confirmation hands the same outcome back. So they're taken once per
// result, as it arrives, bound to each row object, and removed from the
// result: nothing reads them by place again. A result whose rows were seen
// before (the same outcome handed back, a copy of a result already taken) is
// never bound again; a row without a key (a new one, a string `_id`, a
// result read back from the results store) is keyed by its cells.

type Keyed = { rows: Cell[][]; row_keys?: (Record<string, unknown> | null)[] | null };

const keys = new WeakMap<object, Record<string, unknown>>();
/** Every row a result brought when it was taken. */
const seen = new WeakSet<object>();

/** Binds `result`'s exact keys to its rows, once, as it arrives. */
export function takeRowKeys(result: Keyed): void {
  const r = toRaw(result);
  const list = r.row_keys;
  if (list !== undefined) delete r.row_keys;
  const rows = r.rows.map((row) => toRaw(row));
  // Rows seen before were taken already, maybe since rearranged: their
  // places no longer say whose key is whose.
  const fresh = rows.every((row) => !seen.has(row));
  for (const row of rows) seen.add(row);
  if (!list || !fresh || list.length !== rows.length) return;
  list.forEach((k, i) => {
    if (k && typeof k === 'object' && !Array.isArray(k)) keys.set(rows[i], k);
  });
}

/** The exact key values the driver gave for `row` (column → value), if any. */
export function rowKeyOf(row: Cell[]): Record<string, unknown> | undefined {
  return keys.get(toRaw(row));
}
