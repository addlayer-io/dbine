// How each SQL dialect writes a name (a table, a column, an alias) that the
// editor inserts: bare where it reads back as the same name, else in the
// dialect's quotes with the quote inside escaped. `dialect` is the driver's
// (DriverInfo.dialect; 'cql' for CQL).

/** Words no dialect takes as a bare name, or that enough of them reserve
 *  to quote everywhere (quoting a name is never wrong, only longer). */
const RESERVED = new Set(`
  add all alter and any as asc authorization between both by case cast check collate column constraint
  create cross current_date current_time current_timestamp current_user default delete desc distinct
  drop else end except exists false fetch for foreign from full grant group having in index inner insert
  intersect interval into is join key leading left like limit localtime localtimestamp natural not null
  offset on only or order outer over partition primary references returning right row rows select
  session_user set some table then to top trailing true union unique update user using values when where
  window with
`.trim().split(/\s+/));

/** What one dialect reserves besides. */
const RESERVED_IN: Record<string, readonly string[]> = {
  oracle: ['access', 'audit', 'cluster', 'comment', 'compress', 'connect', 'date', 'file', 'level', 'lock', 'long',
    'minus', 'mode', 'number', 'option', 'prior', 'public', 'raw', 'rename', 'resource', 'rowid', 'rownum', 'session',
    'share', 'size', 'start', 'successful', 'synonym', 'sysdate', 'uid', 'validate', 'view', 'whenever'],
  mssql: ['backup', 'break', 'browse', 'bulk', 'clustered', 'database', 'deny', 'file', 'identity', 'kill',
    'nonclustered', 'percent', 'plan', 'print', 'proc', 'procedure', 'public', 'raiserror', 'read', 'rule',
    'schema', 'tran', 'transaction', 'trigger', 'truncate', 'view'],
  mysql: ['accessible', 'change', 'database', 'databases', 'div', 'dual', 'explain', 'keys', 'kill', 'load',
    'lock', 'match', 'mod', 'range', 'read', 'regexp', 'rename', 'replace', 'schema', 'show', 'sql', 'use', 'write'],
};
RESERVED_IN.sybase = RESERVED_IN.mssql;

/** Dialects that write a bare name in upper case (Oracle, Db2…) or in lower
 *  case (PostgreSQL, CQL): there a name in the other case needs quotes. */
const UPPER = new Set(['oracle', 'db2', 'snowflake', 'exasol', 'netezza', 'altibase']);
const LOWER = new Set(['postgres', 'cql']);

const BRACKETS = new Set(['mssql', 'sybase', 'access']);
const BACKTICKS = new Set(['mysql', 'mariadb', 'bigquery', 'spanner', 'hive', 'sparksql', 'databricks', 'clickhouse',
  'n1ql', 'drill', 'tdengine', 'iotdb', 'ksql', 'orientdb']);
/** Backticks with backslash escapes inside (GoogleSQL, ClickHouse). */
const BACKSLASHES = new Set(['bigquery', 'spanner', 'clickhouse']);

/** Whether some dialect reserves `word` (an alias the editor makes up must
 *  read as a name on all of them). */
export function reservedAnywhere(word: string): boolean {
  const lower = word.toLowerCase();
  return RESERVED.has(lower) || Object.values(RESERVED_IN).some((words) => words.includes(lower));
}

/** `name` in the dialect's quotes, always. */
export function quoteIdent(name: string, dialect: string): string {
  if (BRACKETS.has(dialect)) return `[${name.replaceAll(']', ']]')}]`;
  if (BACKSLASHES.has(dialect)) {
    let inner = '';
    for (const ch of name) inner += ch === '\\' || ch === '`' ? `\\${ch}` : ch;
    return `\`${inner}\``;
  }
  if (BACKTICKS.has(dialect)) return `\`${name.replaceAll('`', '``')}\``;
  return `"${name.replaceAll('"', '""')}"`;
}

/** Whether `name` written bare reads back as itself in `dialect`. */
export function bareIdent(name: string, dialect: string): boolean {
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(name)) return false;
  const lower = name.toLowerCase();
  if (RESERVED.has(lower) || RESERVED_IN[dialect]?.includes(lower)) return false;
  if (UPPER.has(dialect)) return name === name.toUpperCase();
  if (LOWER.has(dialect)) return name === lower;
  return true;
}

/** `name` as the dialect reads it: bare when it can be, else quoted. */
export function writeIdent(name: string, dialect: string): string {
  return bareIdent(name, dialect) ? name : quoteIdent(name, dialect);
}
