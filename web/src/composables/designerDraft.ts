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

/** A CHECK expression without its string literals ('…', with '' inside), so a word in a
 *  literal never reads as a column. */
const withoutLiterals = (expr: string) => expr.replace(/'(?:[^']|'')*'/g, "''");

/** Whether `expr` names `column`: as a whole word (not part of a longer name) or quoted as
 *  "…", `…` or […], ignoring case (when unsure, the CHECK goes with the column). */
function namesColumn(expr: string, column: string): boolean {
  const e = withoutLiterals(expr).toLowerCase();
  const c = column.toLowerCase();
  if (e.includes(`"${c}"`) || e.includes(`\`${c}\``) || e.includes(`[${c}]`)) return true;
  const esc = c.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return new RegExp(`(^|[^\\w$#@"\`\\[])${esc}($|[^\\w$#@"\`\\]])`, 'u').test(e);
}

/** The CHECK constraints that name one of `columns`: they can't stay once those columns go
 *  (the engine refuses to drop a column a CHECK uses, or the rebuilt table fails). */
export function checksUsing<T extends { expression: string }>(checks: T[] | undefined, columns: string[]): T[] {
  if (!checks?.length || !columns.length) return [];
  return checks.filter((k) => columns.some((c) => namesColumn(k.expression, c)));
}
