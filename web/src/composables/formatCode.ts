import type { SqlLanguage } from 'sql-formatter';
import type { Language } from '../api/types';
import { DEFAULT_PROFILE, toFormatOptions, type FormatProfile } from './formatProfiles';
import { rt } from './i18nLabels';
import { lexRegions, lexSyntax } from './sqlLexer';

// "Formatear" in the query editor, per language. The formatters load on first
// use (dynamic import), so they don't weigh on the app's start.
// - SQL (and CQL): sql-formatter, with the driver's dialect.
// - JSON / MongoDB shell: JSON when it parses, else js-beautify.
// - Redis, Flux, Cypher, DAX: no formatter (the button says why). DAX has
//   none that runs in the app; the hosted ones would get the user's code.

/** Why a language can't be formatted, or null when it can. KDB+'s q
 *  (dialect `q`, labelled with Redis's language) has no formatter either. */
export function formatUnavailable(language: Language | undefined, dialect = ''): string | null {
  if (dialect === 'q') return rt('core:format.unavailable');
  switch (language ?? 'sql') {
    case 'sql':
    case 'cql':
    case 'json':
      return null;
    case 'redis':
      return rt('core:format.redis');
    case 'dax':
      return rt('core:format.dax');
    default:
      return rt('core:format.unavailable');
  }
}

/** DBine's dialect ids → sql-formatter's languages ('sql' for the rest). */
const SQL_LANGUAGES: Record<string, SqlLanguage> = {
  mssql: 'transactsql',
  sybase: 'transactsql',
  postgres: 'postgresql',
  mysql: 'mysql',
  mariadb: 'mariadb',
  sqlite: 'sqlite',
  oracle: 'plsql',
  db2: 'db2',
  hive: 'hive',
  sparksql: 'spark',
  databricks: 'spark',
  trino: 'trino',
  snowflake: 'snowflake',
  bigquery: 'bigquery',
  redshift: 'redshift',
  n1ql: 'n1ql',
  duckdb: 'duckdb',
  tidb: 'tidb',
  singlestore: 'singlestoredb',
  clickhouse: 'clickhouse',
};

/** `{{parámetro}}` of Library scripts stays as one token. */
const PARAM = String.raw`\{\{[^{}]+\}\}`;

/** Whether the editor's formatter takes profiles: sql-formatter's languages
 *  (SQL and CQL). JSON/MongoDB keep their own formatter. */
export function profilesApply(language: Language | undefined, dialect: string): boolean {
  const lang = language ?? 'sql';
  return dialect !== 'q' && (lang === 'sql' || lang === 'cql');
}

/** The text with each `{{parameter}}` in its code (not in a string, a
 *  comment or a quoted name) swapped for a placeholder sql-formatter reads as
 *  a plain name on every dialect (T-SQL's ignores `paramTypes`), and the way
 *  back. A placeholder has its parameter's length, so the layout (which
 *  measures `expressionWidth` in characters) is the same as with the
 *  parameter; only digits and `_`, so no case option changes it. */
function hideParams(text: string, dialect: string): { text: string; restore: (formatted: string) => string } {
  const found: { start: number; end: number }[] = [];
  for (const r of lexRegions(text, lexSyntax('sql', dialect))) {
    if (r.kind !== 'code') continue;
    for (const m of text.slice(r.start, r.end).matchAll(new RegExp(PARAM, 'g'))) {
      found.push({ start: r.start + m.index, end: r.start + m.index + m[0].length });
    }
  }
  if (!found.length) return { text, restore: (s) => s };
  const swaps: [placeholder: string, param: string][] = [];
  let hidden = '';
  let from = 0;
  found.forEach(({ start, end }, i) => {
    let placeholder = `_${i}`.padEnd(end - start, '_');
    // Never one the text already has (it would come back as a parameter).
    while (text.includes(placeholder)) placeholder += '_';
    swaps.push([placeholder, text.slice(start, end)]);
    hidden += text.slice(from, start) + placeholder;
    from = end;
  });
  hidden += text.slice(from);
  return { text: hidden, restore: (s) => swaps.reduce((out, [placeholder, param]) => out.split(placeholder).join(param), s) };
}

async function formatSql(text: string, dialect: string, profile: FormatProfile): Promise<string> {
  const { format } = await import('sql-formatter');
  const language: SqlLanguage = SQL_LANGUAGES[dialect] ?? 'sql';
  const one = (sql: string) =>
    format(sql, {
      language,
      ...toFormatOptions(profile),
      paramTypes: { custom: [{ regex: PARAM }] },
    });
  const params = hideParams(text, dialect);
  // T-SQL batches: `GO` is a client separator, not SQL; each batch alone.
  const batches = language === 'transactsql' ? splitBatches(params.text) : null;
  if (batches) {
    return params.restore(
      batches
        .map((b) => b.trim())
        .filter(Boolean)
        .map(one)
        .join('\nGO\n\n')
        .concat('\nGO\n'),
    );
  }
  return params.restore(one(params.text));
}

/** sql-formatter's no-format comments (its own `DISABLE_COMMENT` token). */
const NO_FORMAT_COMMENT = /\/\* *sql-formatter-(disable|enable) *\*\//g;
const GO_LINE = /^\s*GO\s*$/i;

/** A T-SQL script's batches, raw and in order, split at its `GO` lines; null
 *  when no `GO` line lies outside a no-format region (a `GO` inside one is
 *  text the user keeps as written, not a separator). */
export function splitBatches(text: string): string[] | null {
  const batches: string[] = [];
  let current: string[] = [];
  let inside = false;
  for (const line of text.split('\n')) {
    if (!inside && GO_LINE.test(line)) {
      batches.push(current.join('\n'));
      current = [];
      continue;
    }
    current.push(line);
    // The last no-format comment on the line decides what follows it.
    let last: string | undefined;
    for (const m of line.matchAll(NO_FORMAT_COMMENT)) last = m[1];
    if (last) inside = last === 'disable';
  }
  if (!batches.length) return null;
  const rest = current.join('\n');
  if (rest.trim()) batches.push(rest);
  return batches;
}

async function formatJs(text: string): Promise<string> {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    // MongoDB shell: JavaScript.
    const { js } = await import('js-beautify');
    return js(text, { indent_size: 2, brace_style: 'collapse', end_with_newline: false });
  }
}

/** The text formatted for its language, SQL and CQL with `profile`; throws
 *  with the reason when it can't. */
export async function formatCode(
  text: string,
  language: Language | undefined,
  dialect: string,
  profile: FormatProfile = DEFAULT_PROFILE,
): Promise<string> {
  const lang = language ?? 'sql';
  const why = formatUnavailable(lang, dialect);
  if (why) throw new Error(why);
  if (!text.trim()) return text;
  return lang === 'json' ? formatJs(text) : formatSql(text, lang === 'cql' ? '' : dialect, profile);
}

/** `formatted` ending with the line breaks `original` ended with (sql-formatter
 *  drops them; a T-SQL script already ends in one): none added, none doubled. */
export function keepTrailingNewlines(original: string, formatted: string): string {
  return formatted.replace(/(\r?\n)+$/, '') + (/(\r?\n)+$/.exec(original)?.[0] ?? '');
}

/** Load sql-formatter ahead of a paste that formats (it loads on first use). */
export function preloadFormatter(): void {
  void import('sql-formatter');
}
