import type { SyncConfirmItem, SyncRunResult } from '../api/compare';

// A schema sync that may ask first (docs/script-execution.md): on a
// production database `schema_sync_run` runs nothing until confirmed and
// answers with the statements to confirm. No Vue or Tauri imports, so
// `node --test` loads it (syncRun.test.mjs).

/** Runs with `quiet` as its confirmation; on `needs_confirmation`, asks with those items and runs again
 *  confirmed. null: declined (nothing ran). */
export async function runConfirmed(
  run: (confirmProduction: boolean) => Promise<SyncRunResult>,
  ask: (items: SyncConfirmItem[]) => Promise<boolean>,
  quiet: boolean,
): Promise<SyncRunResult | null> {
  const first = await run(quiet);
  if (!first.needs_confirmation?.length) return first;
  if (!(await ask(first.needs_confirmation))) return null;
  return run(true);
}
