// Development only: dev-preview.html?view=query&confirm=1, the editor on the
// production connection with an UPDATE. `execute_query` answers as the
// backend does on production: the first call asks (`needs_confirmation`,
// RunConfirmDialog opens), the one with `confirmed_unsafe` runs.
// `window.__runs` lists each call's `confirmed_unsafe`, for the checks of
// what a keystroke confirmed.
import type { ExecuteResponse } from '../api/types';

export const PROD_RUN_SQL = 'update ventas.clientes set activo = 0 where id = 7';

export function prodRunInvoke(args: Record<string, unknown> | undefined): ExecuteResponse {
  const w = window as unknown as { __runs?: boolean[] };
  const runs = (w.__runs ??= []);
  const confirmed = !!args?.confirmed_unsafe;
  runs.push(confirmed);
  const sql = String(args?.sql ?? '');
  const done: ExecuteResponse = { results: [], messages: [], error: null, elapsed_ms: 3, plans: [], log: [], errors: [] };
  if (args?.confirm_changes && !confirmed) {
    return { ...done, needs_confirmation: [{ keyword: 'UPDATE', start: 0, end: sql.length, line: 1, destructive: false }] };
  }
  return { ...done, messages: ['1 fila actualizada'] };
}
