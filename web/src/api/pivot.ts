import { invoke } from '@tauri-apps/api/core';
import type { Measure, PivotGroups } from './types';

// The pivot table over the whole result of its query (results grid and
// notebook cells). Mirrors src-tauri/src/commands/pivot.rs. Each run opens a
// read-only session of its own, `pivot:<pivotId>`: it never touches the
// tab's or the cell's session, and `cancel` stops it. A DataFrame SQL cell's
// pivot (`notebookTab`) is grouped by DuckDB on that notebook tab's session
// instead; `chartApi.cancelNotebook` stops it.

export const pivotApi = {
  /** The groups by `keys` (row fields, then column fields) of every row
   *  `query` returns, with `measures`: on the server where the engine can
   *  (`method: 'server'`), else in DBine (up to 1,000,000 rows,
   *  `rows_capped`). `pivotId`: any id unique among running pivots. */
  aggregate: (a: { pivotId: string; connectionId: string; database: string; query: string; keys: string[]; measures: Measure[]; notebookTab?: string | null }) =>
    invoke<PivotGroups>('pivot_aggregate', {
      args: { pivot_id: a.pivotId, connection_id: a.connectionId, database: a.database, query: a.query, keys: a.keys, measures: a.measures, notebook_tab: a.notebookTab ?? null },
    }),
  /** Stop the run started with `pivotId` (it then fails with kind 'cancelled'). */
  cancel: (pivotId: string) => invoke<void>('cancel_query', { args: { session_id: `pivot:${pivotId}` } }),
};
