import type { CheckedUnit, LintFinding, SkippedUnit } from '../api/lint';
import type { ScriptUnit } from '../api/types';

// "Verificar sintaxis" (⌘⇧K): what the server's parser rejected, as editor
// marks (rule `syntax-server`). They belong to the text that was checked:
// the next edit takes them away, and the linter's switches don't hide them.

/** A check's marks and the text they were found in. */
export interface ServerSyntax { doc: string; findings: LintFinding[] }

/** Findings of a check of a text that started at `from` in `doc`, at `doc`'s
 *  positions, with their lines. */
export function shiftFindings(found: LintFinding[], from: number, doc: string): LintFinding[] {
  return found.map((f) => {
    const start = Math.min(from + f.start, doc.length);
    const end = Math.min(Math.max(from + f.end, start), doc.length);
    let line = 1;
    for (let i = doc.indexOf('\n'); i >= 0 && i < start; i = doc.indexOf('\n', i + 1)) line++;
    return { ...f, start, end, line };
  });
}

/** The check's findings while the text is the one checked; none after an edit. */
export function serverFindings(state: ServerSyntax | null, doc: string): LintFinding[] {
  return state && state.doc === doc ? state.findings : [];
}

/** The parser's or server's own words, shown under the lead in the tooltip;
 *  '' when none. */
export function findingDetail(f: Pick<LintFinding, 'params'>): string {
  return f.params?.detail ?? '';
}

/** The first words every engine's server check reads: queries and DML
 *  (`READS_AND_DML` in crates/dbine-driver/src/syntax.rs, and PostgreSQL's
 *  VALUES and TABLE). Engines that only prepare or plan leave the rest out. */
const CHECKED_WORDS = new Set(['select', 'with', 'insert', 'update', 'delete', 'merge', 'values', 'table']);

/** The first `n` words of a statement, lowercase, past comments and opening
 *  parentheses. */
function firstWords(text: string, n: number): string[] {
  const out: string[] = [];
  const word = /[A-Za-z_][A-Za-z0-9_]*/y;
  let i = 0;
  while (i < text.length && out.length < n) {
    if (text.startsWith('--', i)) {
      const nl = text.indexOf('\n', i);
      i = nl < 0 ? text.length : nl + 1;
    } else if (text.startsWith('/*', i)) {
      const close = text.indexOf('*/', i + 2);
      i = close < 0 ? text.length : close + 2;
    } else if (/[\s(]/.test(text[i])) {
      i++;
    } else {
      word.lastIndex = i;
      const m = word.exec(text);
      if (!m) break;
      out.push(m[0].toLowerCase());
      i += m[0].length;
    }
  }
  return out;
}

/** What may stand between CREATE and TABLE or INDEX. */
const DDL_MODIFIERS = new Set([
  'or', 'replace', 'alter', 'temp', 'temporary', 'global', 'local', 'unlogged', 'external', 'transient', 'volatile',
  'unique', 'clustered', 'nonclustered', 'columnstore', 'fulltext', 'spatial', 'bitmap', 'xml', 'primary',
]);

/** CREATE or ALTER of a table or an index (`CREATE UNIQUE CLUSTERED INDEX`,
 *  `CREATE OR REPLACE TEMP TABLE`…): checked neither while typing nor on
 *  the server, on any engine (DDL is never run to check it). */
function tableOrIndexDdl(words: string[]): boolean {
  if (words[0] !== 'create' && words[0] !== 'alter') return false;
  const object = words.slice(1).find((w) => !DDL_MODIFIERS.has(w));
  return object === 'table' || object === 'index';
}

/** The statements of a checked text that the server check didn't read, so
 *  the result says "no se verificó" for them instead of passing them as
 *  clean. Client commands (`DELIMITER`) never reach the server and don't
 *  count. `units`, `found` and `checked` share positions (those of the
 *  checked text).
 *
 *  `checked` is what the server says it parsed: a statement is verified
 *  only when one of them covers it. An older driver host or Bastion
 *  answers it empty, and then the guess is conservative: blocks and routine
 *  bodies, CREATE/ALTER of tables and indexes, and, outside T-SQL batches
 *  (which the server parses whole), whatever isn't a query or DML count as
 *  not read; a statement the server marked was read. */
export function uncheckedStatements<U extends Pick<ScriptUnit, 'text' | 'start' | 'end' | 'kind'>>(
  units: U[],
  found: Pick<LintFinding, 'start'>[],
  checked: Pick<CheckedUnit, 'start' | 'end'>[] = [],
): U[] {
  return units.filter((u) => {
    if (u.kind === 'client_command') return false;
    if (checked.length) return !checked.some((c) => c.start <= u.start && u.end <= c.end);
    if (found.some((f) => f.start >= u.start && f.start <= u.end)) return false;
    if (u.kind === 'block') return true;
    const words = firstWords(u.text, 5);
    if (tableOrIndexDdl(words)) return true;
    return u.kind !== 'batch' && !CHECKED_WORDS.has(words[0] ?? '');
  });
}

/** Marks for the statements the check left out (`SyntaxCheck.skipped`): an
 *  info on the first line of each, with why (`translate`: the backend's
 *  Spanish in the UI's language). At the checked text's positions. */
export function skippedFindings(skipped: SkippedUnit[], text: string, translate: (reason: string) => string): LintFinding[] {
  return skipped.map((u) => {
    const nl = text.indexOf('\n', u.start);
    const end = nl >= 0 && nl < u.end ? nl : u.end;
    return { rule: 'syntax-skipped', severity: 'info', start: u.start, end, line: u.line, params: { reason: translate(u.reason) } };
  });
}

/** The reasons a check left statements out, each with how many, in the
 *  order they first came. */
export function skipReasons(skipped: Pick<SkippedUnit, 'reason'>[]): { reason: string; count: number }[] {
  const out: { reason: string; count: number }[] = [];
  for (const { reason } of skipped) {
    const seen = out.find((r) => r.reason === reason);
    if (seen) seen.count++;
    else out.push({ reason, count: 1 });
  }
  return out;
}

/** What a check was asked about: its text, connection and database. */
export interface CheckTarget { doc: string; connectionId: string; database: string }

/** Whether a check's (late) answer still belongs to the tab: the same text,
 *  on the same connection and database, as when it was asked. */
export function stillCurrent(asked: CheckTarget, now: CheckTarget): boolean {
  return asked.doc === now.doc && asked.connectionId === now.connectionId && asked.database === now.database;
}
