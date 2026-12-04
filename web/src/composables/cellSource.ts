import type { CellAddress } from '../api/cells';
import type { TableSchema } from '../api/schema-types';
import type { Cell, ObjectRef, ResultColumn } from '../api/types';
import { comparableType } from './gridEdit';

// Where a result's cell lives, for the value viewer's whole-value read
// (`cell_value`): the rows' table, the key that finds exactly one row
// (primary key or `_id`, else a unique key whose columns are all in the
// result), and the column. When there's no such address the viewer says why
// and shows what the grid has; it never reads by a key that could match
// another row (a NULL in a unique key, a value `=` can't compare).

export interface CellSource {
  connectionId: string;
  database: string;
  dialect: string;
  /** The engine's name, for the texts. */
  engine: string;
  /** The rows' table; null: not known (then `noRead` says why). */
  table: ObjectRef | null;
  /** Result column name → the table's column (null: an expression of the query). */
  columnOf: (name: string) => string | null;
  /** Table columns that identify a row: the primary key (or `_id`), else a unique key whose columns are all in the result; null: none. */
  keyColumns: string[] | null;
  /** Why no value can be read whole here (the engine can't, the table isn't known); null: it can, row by row. */
  noRead: string | null;
  /** `writes_binary_hex` of the driver. */
  binaryEdits: boolean;
}

/** Why a cell has no address. */
export type NoAddress =
  | { reason: 'noRead' }
  | { reason: 'expression' }
  | { reason: 'noKey' }
  | { reason: 'keyMissing' | 'keyNull' | 'keyNotComparable'; column: string };

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

/** The address of cell `c` of `row`, or why it has none. */
export function cellAddress(s: CellSource, columns: ResultColumn[], row: Cell[], c: number): CellAddress | NoAddress {
  if (s.noRead || !s.table) return { reason: 'noRead' };
  const column = s.columnOf(columns[c]?.name ?? '');
  if (column === null) return { reason: 'expression' };
  if (!s.keyColumns) return { reason: 'noKey' };
  const key: [string, Cell][] = [];
  for (const k of s.keyColumns) {
    const i = columns.findIndex((col) => {
      const of = s.columnOf(col.name);
      return of !== null && same(of, k);
    });
    if (i < 0) return { reason: 'keyMissing', column: k };
    if (row[i] === null || row[i] === undefined) return { reason: 'keyNull', column: k };
    if (!comparableType(columns[i], s.dialect)) return { reason: 'keyNotComparable', column: k };
    key.push([k, row[i]]);
  }
  return { connectionId: s.connectionId, database: s.database, table: s.table, key, column, types: columns };
}

/** The unique key of `table` that identifies a row of a result with these
 *  `columns` (the table's names): among its unique indexes whose columns are
 *  all there (case-insensitive), the one with fewest columns (ties: the first
 *  declared). A partial unique index (with a filter) doesn't count: rows
 *  outside it may repeat its values. Null: none. */
export function uniqueKey(table: Pick<TableSchema, 'indexes'> | undefined, columns: string[]): string[] | null {
  let best: string[] | null = null;
  for (const ix of table?.indexes ?? []) {
    if (!ix.unique || ix.filter || !ix.columns.length) continue;
    if (!ix.columns.every((k) => columns.some((c) => same(c, k)))) continue;
    if (!best || ix.columns.length < best.length) best = ix.columns;
  }
  return best;
}
