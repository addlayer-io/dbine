import { invoke } from '@tauri-apps/api/core';
import type { LookupRow, ObjectRef } from './types';

// The cell editor's foreign-key list (src-tauri/src/commands/schema.rs,
// docs/api-commands.md).

/** Rows of `table` for the cell editor's list; null when the engine (or its driver host) has no lookup. */
export const lookupRows = (connectionId: string, database: string, table: ObjectRef, keyColumns: string[],
  labelColumn: string | null, search: string, limit = 50) =>
  invoke<LookupRow[] | null>('lookup_rows', { args: { connection_id: connectionId, database, table,
    key_columns: keyColumns, label_column: labelColumn, search, limit } });
