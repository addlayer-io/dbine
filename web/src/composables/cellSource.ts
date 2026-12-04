import type { CellAddress } from '../api/cells';
import type { TableSchema } from '../api/schema-types';
import type { Cell, ObjectRef, ResultColumn } from '../api/types';
import { t } from '../i18n';
import { comparableType, keyCell, type ExactKeys, type KeyValue } from './gridEdit';

// Where a result's cell lives, for the value viewer's whole-value read
// (`cell_value`): the rows' table, the key that finds exactly one row
// (primary key or `_id`, else a unique key whose columns are all in the
// result), and the column. When there's no such address the viewer says why
// and shows what the grid has; it never reads by a key that could match
// another row (a NULL in a unique key, a value `=` can't compare). Where
// the driver gave a row's exact key (MongoDB's compound `_id`), it goes as
// that, never as the cell's text (gridEdit.keyCell).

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
  /** The driver's exact key values of a row (`StatementResult.row_keys`). */
  exactKeys?: ExactKeys;
}

/** Why a cell has no address. */
export type NoAddress =
  | { reason: 'noRead' | 'expression' | 'noKey' | 'newRow' | 'edited' }
  | { reason: 'keyMissing' | 'keyNull' | 'keyNotComparable' | 'keyFieldOrder'; column: string };

export const isAddress = (a: CellAddress | NoAddress): a is CellAddress => !('reason' in a);

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

/** The address of cell `c` of `row`, or why it has none. */
export function cellAddress(s: CellSource, columns: ResultColumn[], row: Cell[], c: number): CellAddress | NoAddress {
  if (s.noRead || !s.table) return { reason: 'noRead' };
  const column = s.columnOf(columns[c]?.name ?? '');
  if (column === null) return { reason: 'expression' };
  if (!s.keyColumns) return { reason: 'noKey' };
  const key: [string, KeyValue][] = [];
  const exact = s.exactKeys?.(row);
  for (const k of s.keyColumns) {
    const i = columns.findIndex((col) => {
      const of = s.columnOf(col.name);
      return of !== null && same(of, k);
    });
    if (i < 0) return { reason: 'keyMissing', column: k };
    if (exact && Object.hasOwn(exact, k)) {
      const cell = keyCell(k, row[i], exact);
      if ('reason' in cell) return { reason: cell.reason, column: k };
      key.push([k, cell.value]);
      continue;
    }
    if (row[i] === null || row[i] === undefined) return { reason: 'keyNull', column: k };
    if (!comparableType(columns[i], s.dialect)) return { reason: 'keyNotComparable', column: k };
    key.push([k, row[i]]);
  }
  return { connectionId: s.connectionId, database: s.database, table: s.table, key, column, types: columns };
}

/** The address of a grid's cell: none for a row not in the table yet or a
 *  cell with a change not saved (the table has another value), nor without a
 *  source (the result's table isn't known). */
export function addressFor(
  s: CellSource | null | undefined, columns: ResultColumn[], row: Cell[], c: number, state: { added: boolean; edited: boolean },
): CellAddress | NoAddress {
  if (!s || s.noRead || !s.table) return { reason: 'noRead' };
  if (state.added) return { reason: 'newRow' };
  if (state.edited) return { reason: 'edited' };
  return cellAddress(s, columns, row, c);
}

/** Why a cell has no address, as the viewer says it. */
export function noAddressText(n: NoAddress, s: CellSource | null | undefined): string {
  switch (n.reason) {
    case 'noRead': return s?.noRead ?? t('results:viewer.reasons.noTable');
    case 'keyMissing':
    case 'keyNull':
    case 'keyNotComparable':
    case 'keyFieldOrder': return t(`results:viewer.reasons.${n.reason}`, { column: n.column });
    default: return t(`results:viewer.reasons.${n.reason}`);
  }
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
