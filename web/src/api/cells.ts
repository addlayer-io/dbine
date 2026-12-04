import { invoke } from '@tauri-apps/api/core';
import type { Cell, ObjectRef, ResultColumn } from './types';

// The value viewer. Mirrors src-tauri/src/commands/cells.rs. A value the
// grid cut (binary past 1 KiB, a long text) is read again whole by its
// row's key, up to the viewer's limit, on a read-only session of its own
// (`cell:<requestId>`): `cancel` stops it when the viewer closes. Only for
// drivers whose `supports_cell_value` is set.

/** Where a cell lives: its row's table and key (primary key, `_id`, or a
 *  unique key with its values as the grid has them; a document key, such as
 *  MongoDB's compound `_id`, as the document) and its column. */
export interface CellAddress {
  connectionId: string;
  database: string;
  table: ObjectRef;
  key: [string, Cell | Record<string, unknown> | unknown[]][];
  column: string;
  /** The result's columns, for typed key literals; may be empty. */
  types: ResultColumn[];
}

/** `dbine_driver::CellValue`. */
export interface CellValueReply {
  /** As the grid gives it (binary as `0x…`), whole up to the limit. */
  value: Cell;
  /** A row has that key (false: none does any more; `value` is null). */
  found: boolean;
  /** Cut at the limit (a binary's hex also ends in `…`). */
  truncated: boolean;
}

/** A file read as a cell's value (`read_value_file`). */
export interface ValueFile {
  /** `0x…` hex (binary) or the file's UTF-8 text. */
  value: string;
  /** The file's size in bytes. */
  size: number;
}

export const cellsApi = {
  /** The cell at `a`, whole up to `maxBytes` (clamped to 1–128 MiB).
   *  `requestId`: any id unique among running reads. */
  value: (a: CellAddress, requestId: string, maxBytes: number) =>
    invoke<CellValueReply>('cell_value', {
      args: { request_id: requestId, connection_id: a.connectionId, database: a.database, table: a.table, key: a.key, column: a.column, types: a.types, max_bytes: maxBytes },
    }),
  /** Stop the read started with `requestId` (it then fails with kind 'cancelled'). */
  cancel: (requestId: string) => invoke<void>('cancel_query', { args: { session_id: `cell:${requestId}` } }),
  /** "Cargar desde archivo…": `path` as `0x…` hex (`asBytes`) or UTF-8 text, up to 16 MiB. */
  readFile: (path: string, asBytes: boolean) => invoke<ValueFile>('read_value_file', { args: { path, as_bytes: asBytes } }),
};
