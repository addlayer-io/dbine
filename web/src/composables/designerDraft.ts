// The table designer's draft mode (the ER diagram's side panel,
// docs/er-diagram.md): it edits the diagram's in-memory copy of a table and
// runs nothing. No Vue or Tauri imports, so `node --test` loads it
// (designerDraft.test.mjs).

/** A relation's ON DELETE / ON UPDATE choices (none picked: the engine's default). */
export const FK_ACTIONS = ['CASCADE', 'SET NULL', 'SET DEFAULT', 'RESTRICT', 'NO ACTION'] as const;

/** A designer row's `orig` (its name in the database): in edit mode only, and in a
 *  diagram's draft only when the database has it (`baseNames`), so a column added
 *  earlier in the draft stays new. */
export function origOf(name: string, alter: boolean, baseNames: ReadonlySet<string> | null): string | null {
  if (!alter) return null;
  return !baseNames || baseNames.has(name) ? name : null;
}
