import { Channel, invoke } from '@tauri-apps/api/core';
import { ResultRows, type RowBatch } from '../api/resultRows';
import type { StatementResult } from '../api/types';

// A result cut at "Filas máx.", read whole again for "Reemplazar todo"
// (src-tauri/src/commands/whole_result.rs): its own statement runs again on
// a read-only session of its own, and its rows come through a channel, in
// batches, as an editor run's do. `cancel_query` on `whole:<readId>` stops it.

export interface WholeRead {
  readId: string;
  connectionId: string;
  database: string;
  /** The script the result came from (or its own statement). */
  sql: string;
  /** The result's statement and which of its results it is. */
  statement: number | null;
  set: number;
  /** Its index in the script's outcome (a driver that runs scripts whole). */
  resultIndex: number;
}

interface WholeResponse {
  result: StatementResult | null;
  row_batches: number;
  cancelled?: boolean;
}

/** The result with every row, or null when it was cancelled. `onRows`:
 *  rows received so far (the progress). */
export async function readWholeResult(a: WholeRead, onRows?: (n: number) => void): Promise<StatementResult | null> {
  let got = 0;
  const rows = new ResultRows();
  let channel: Channel<RowBatch> | null = null;
  try {
    channel = new Channel<RowBatch>((m) => {
      rows.add(m);
      got += m.rows.length;
      onRows?.(got);
    });
  } catch { /* outside Tauri: the response carries them */ }
  const res = await invoke<WholeResponse>('read_whole_result', {
    rows: channel,
    args: {
      read_id: a.readId, connection_id: a.connectionId, database: a.database, sql: a.sql,
      statement: a.statement, set: a.set, result_index: a.resultIndex,
    },
  });
  if (res.cancelled || !res.result) return null;
  if (channel) {
    await rows.complete(res.row_batches);
    rows.fill([res.result]);
  }
  return res.result;
}

export function cancelWholeRead(readId: string): Promise<void> {
  return invoke<void>('cancel_query', { args: { session_id: `whole:${readId}` } });
}
