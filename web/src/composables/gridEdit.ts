import type { Cell, ObjectRef, ResultColumn, ScriptMode } from '../api/types';
import { t } from '../i18n';
import { useConnectionsStore } from '../stores/connections';
import { rowversionTimestamp } from './completionMeta';
import { blockCommentEnd, nestsComments } from './sqlLexer';
import { isDense, parseVector, scriptValue, vectorMeta } from './vector';

// Editing cells of a result: which table the rows come from, which columns
// identify a row, and the changes to turn into UPDATE code (the driver writes
// it: `update_script`). DBine never runs it: the code goes to the query.
// Vector columns are never in the WHERE (except the vector that keys each
// row, where the driver says so: Ahnlich), and their values go to the
// driver as JSON arrays of numbers (composables/vector.ts).

/** Edited values: row index → column index → new value. */
export type Edits = Record<number, Record<number, Cell>>;

/** A value as the driver's scripts take it: a cell, or a vector's numbers. */
export type ScriptValue = Cell | number[];

/** A key value as the driver finds a row by it: a script value, or the
 *  driver's exact value of the row's key (a document: MongoDB's compound
 *  `_id`, see `keyCell`). */
export type KeyValue = ScriptValue | Record<string, unknown> | unknown[];

export interface RowChange {
  key: [string, KeyValue][];
  set: [string, ScriptValue][];
  /** The whole original row (engines that rewrite rows whole use it). */
  row: [string, ScriptValue][];
  /** The columns of `set` whose value is bytes the user gave as such (a
   *  file loaded into the cell): the driver writes them as bytes whatever
   *  the column's type says, an empty file too (`RowChange::binary`). Left
   *  out when there are none. */
  binary?: string[];
}

/** Which cells of a row's edits (or of a new row's cells) hold bytes the
 *  user gave as such, by column index: a file loaded into the cell. */
export type BytesOf = (cells: Record<number, Cell>) => ReadonlySet<number> | undefined;

export interface EditSetup {
  target: ObjectRef;
  /** Columns in the WHERE: the primary key, or every column (`all`). */
  keyColumns: string[];
  all: boolean;
  note: string | null;
  /** Identity / auto-increment columns: a new row that sets one needs the
   *  engine's explicit-value switch (SQL Server's IDENTITY_INSERT…). */
  identity: string[];
  /** The driver keys each row by its vector (`vector_is_key`: Ahnlich), so
   *  a vector in the primary key finds the row by its float32 numbers. */
  vectorKey?: boolean;
}

/** A new row (or document): the values set, by column / field name. Columns
 *  left out take the table's default (or the engine's generated id). */
export type NewRow = [string, unknown][];

const IDENT = String.raw`(?:"(?:[^"]|"")+"|\[[^\]]+\]|` + '`[^`]+`' + String.raw`|[\p{L}_#@$][\p{L}\p{N}_#@$]*)`;
const QUALIFIED = new RegExp(String.raw`^(${IDENT})(?:\s*\.\s*(${IDENT}))?(?:\s*\.\s*(${IDENT}))?`, 'u');

function unquote(s: string) {
  if (/^".*"$/.test(s)) return s.slice(1, -1).replace(/""/g, '"');
  if (/^\[.*\]$/.test(s) || /^`.*`$/.test(s)) return s.slice(1, -1);
  return s;
}

/** Statements of a script, split on `;` outside quotes and comments (which
 *  nest where the `dialect` nests them: sqlLexer.ts), comments taken out. */
function statements(sql: string, dialect: string): string[] {
  const nested = nestsComments(dialect);
  const out: string[] = [];
  let cur = '';
  let q: string | null = null;
  for (let i = 0; i < sql.length; i++) {
    const ch = sql[i];
    if (q) {
      cur += ch;
      if (ch === q) q = null;
      continue;
    }
    if (ch === '-' && sql[i + 1] === '-') { const e = sql.indexOf('\n', i); i = e < 0 ? sql.length : e; cur += '\n'; continue; }
    if (ch === '/' && sql[i + 1] === '*') { i = blockCommentEnd(sql, i, nested) - 1; cur += ' '; continue; }
    if (ch === "'" || ch === '"' || ch === '`' || ch === '[') { q = ch === '[' ? ']' : ch; cur += ch; continue; }
    if (ch === ';') { if (cur.trim()) out.push(cur.trim()); cur = ''; continue; }
    cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

/** A MongoDB `find` call, `db.coll.find(` or `db.getCollection("…").find(`. */
const FIND_CALL = String.raw`db\.(?:getCollection\(\s*["']([^"']+)["']\s*\)|([\p{L}_$][\p{L}\p{N}_$.-]*?))\.find(?:One)?\s*\(`;
/** A `find` command document. */
const FIND_DOC = String.raw`\{\s*"find"\s*:\s*"([^"]+)"`;
/** Space and comments before a MongoDB statement. */
const SHELL_LEAD = String.raw`^(?:\s|\/\/[^\n]*|\/\*[^]*?\*\/)*`;

/**
 * The table a result comes from, when its statement is a plain
 * `SELECT … FROM one_table [WHERE / ORDER BY / LIMIT…]` (no joins, unions,
 * grouping), or a MongoDB `db.coll.find(…)`. `resultIndex` is the result set's
 * position among the script's results; `dialect`, the editor's (how its
 * comments nest). `anchored`: the statement starts the script (MongoDB's
 * text from a result's place, see `resultStatement`), so a `find` further
 * on is another statement's.
 */
export function inferTarget(script: string, resultIndex: number, language: string, dialect = '', anchored = false): { target: ObjectRef | null; reason: string | null } {
  const none = (reason: string) => ({ target: null, reason });
  if (language === 'json') {
    const lead = anchored ? SHELL_LEAD : '';
    const m = new RegExp(lead + FIND_CALL, 'u').exec(script) ?? new RegExp(lead + FIND_DOC, 'u').exec(script);
    const name = m?.[1] ?? m?.[2];
    return name ? { target: { kind: 'collection', schema: null, name }, reason: null } : none(t('core:gridEdit.notFind'));
  }
  // Weaviate: a SEARCH (gRPC) or a GraphQL Get of one collection, or a REST
  // list of one.
  if (language === 'graphql') {
    const unit = script.split(/\n\s*\n/).filter((u) => u.trim())[resultIndex] ?? script;
    const search = /^\s*SEARCH\b[^]*?"collection"\s*:\s*"([A-Za-z_]\w*)"/im.exec(unit);
    const get = /\bGet\s*\{\s*([A-Za-z_]\w*)\s*(?:\(|\{)/.exec(unit);
    const rest = /^\s*GET\s+\/v1\/objects\?(?:[^\s]*&)?class=([A-Za-z_]\w*)/im.exec(unit);
    const name = search?.[1] ?? get?.[1] ?? rest?.[1];
    return name ? { target: { kind: 'collection', schema: null, name }, reason: null } : none(t('core:gridEdit.noTable'));
  }
  if (language !== 'sql' && language !== 'cql') return none(t('core:gridEdit.engineCantEdit'));
  const st = pickSelect(script, resultIndex, dialect);
  if (!st) return none(t('core:gridEdit.queryNotFound'));
  if (/^\s*with\b/i.test(st)) return none(t('core:gridEdit.usesWith'));
  if (/\b(join|union|intersect|except|group\s+by|having|distinct)\b/i.test(st)) return none(t('core:gridEdit.combinesRows'));
  // The statement's own FROM, not one of a subquery in the column list.
  const from = topLevelFrom(st);
  if (from < 0) return none(t('core:gridEdit.noTable'));
  const rest = st.slice(from + 4).trimStart();
  const m = QUALIFIED.exec(rest);
  if (!m) return none(t('core:gridEdit.tableUnknown'));
  // Another table after a comma (implicit join), or a subquery.
  const after = rest.slice(m[0].length);
  if (/^\s*(?:(?:as\s+)?[\p{L}_][\p{L}\p{N}_]*\s*)?,/iu.test(after) || rest.trimStart().startsWith('(')) {
    return none(t('core:gridEdit.combinesTables'));
  }
  const parts = [m[1], m[2], m[3]].filter(Boolean).map((p) => unquote(p!));
  const name = parts[parts.length - 1];
  const schema = parts.length >= 2 ? parts[parts.length - 2] : null;
  return { target: { kind: 'table', schema, name }, reason: null };
}

/** The words of a statement outside parentheses, quotes and quoted names,
 *  lowercased, with where each starts. */
function topWords(st: string): { w: string; at: number }[] {
  const out: { w: string; at: number }[] = [];
  let depth = 0;
  for (let i = 0; i < st.length; i++) {
    const ch = st[i];
    if (ch === "'" || ch === '"' || ch === '`' || ch === '[') {
      const close = ch === '[' ? ']' : ch;
      i = st.indexOf(close, i + 1);
      if (i < 0) break;
      continue;
    }
    if (ch === '(') depth++;
    else if (ch === ')') depth--;
    else if (depth === 0 && /[\p{L}_@#]/u.test(ch) && !/[\p{L}\p{N}_@#$]/u.test(st[i - 1] ?? ' ')) {
      const m = /^[\p{L}_@#][\p{L}\p{N}_@#$]*/u.exec(st.slice(i))!;
      out.push({ w: m[0].toLowerCase(), at: i });
      i += m[0].length - 1;
    }
  }
  return out;
}

/** The text of a statement outside parentheses, quotes and quoted names,
 *  each of those blanked out. */
function topText(st: string): string {
  let out = '';
  let depth = 0;
  for (let i = 0; i < st.length; i++) {
    const ch = st[i];
    if (ch === "'" || ch === '"' || ch === '`' || ch === '[') {
      const end = st.indexOf(ch === '[' ? ']' : ch, i + 1);
      const to = end < 0 ? st.length : end;
      out += ' '.repeat(to - i + 1);
      i = to;
      continue;
    }
    if (ch === '(') depth++;
    out += depth > 0 ? ' ' : ch;
    if (ch === ')') depth--;
  }
  return out;
}

/** A variable assigned (`@x = …`, `@x += …`, MySQL's `@x := …`). */
const ASSIGNS = /@[\p{L}\p{N}_@#$]+\s*(?:[-+*/%&|^:]?=)(?!=)/u;

/** Statement keywords that start a statement of their own. */
const STARTS = new Set(['select', 'insert', 'update', 'delete', 'merge', 'exec', 'execute', 'declare', 'set', 'print', 'with']);

/**
 * Whether a statement holds the start of another one: statements written
 * without `;` between them (T-SQL allows it) read as one, and counting them
 * would map a result to the wrong query. A SELECT continues after UNION /
 * INTERSECT / EXCEPT, an INSERT's own source (`INSERT … SELECT`, `INSERT …
 * EXEC`), a CREATE … AS SELECT and a cursor's query; an UPDATE has one SET;
 * ON / FOR DELETE / UPDATE are clauses; `WITH` starts a statement only as a
 * CTE (`WITH name AS`), not a table hint or `WITH TIES`.
 */
function merged(st: string): boolean {
  const words = topWords(st);
  const first = words[0]?.w ?? '';
  let sourced = false;
  let setSeen = false;
  for (let i = 1; i < words.length; i++) {
    const { w } = words[i];
    if (!STARTS.has(w)) continue;
    const prev = words[i - 1].w;
    if (w === 'with') {
      if (words[i + 2]?.w === 'as' || words[i + 1]?.w === 'recursive') return true;
      continue;
    }
    if ((w === 'update' || w === 'delete' || w === 'insert') && (prev === 'on' || prev === 'for' || prev === 'then')) {
      if (prev === 'then' && first !== 'merge') return true;
      continue;
    }
    if (w === 'select' && /^(union|intersect|except|all|distinct)$/.test(prev)) continue;
    if (first === 'insert' && !sourced && (w === 'select' || w === 'exec' || w === 'execute' || w === 'with')
      && !words.slice(0, i).some((x) => x.w === 'values' || x.w === 'default')) {
      sourced = true;
      continue;
    }
    if (first === 'with' && !sourced && /^(select|insert|update|delete|merge)$/.test(w)) {
      sourced = true;
      continue;
    }
    if (first === 'create' && w === 'select' && prev === 'as' && !sourced) {
      sourced = true;
      continue;
    }
    if (first === 'declare' && w === 'select' && prev === 'for' && words.some((x) => x.w === 'cursor') && !sourced) {
      sourced = true;
      continue;
    }
    if (w === 'set' && (first === 'update' || (first === 'with' && sourced)) && !setSeen) {
      setSeen = true;
      continue;
    }
    return true;
  }
  return false;
}

/** A SELECT's rows: none where it writes them `INTO` a table or variables;
 *  unknown where its select list assigns a variable (T-SQL's `SELECT @x =
 *  …`, `@x += …`), which may return rows too. */
function selectRows(st: string): 'rows' | 'none' | 'unknown' {
  const words = topWords(st);
  const from = words.find((x) => x.w === 'from');
  const list = topText(st).slice(0, from ? from.at : st.length);
  if (ASSIGNS.test(list)) return 'unknown';
  if (words.some((x) => x.w === 'into')) return 'none';
  return 'rows';
}

/** INSERT, UPDATE and DELETE return no rows, unless they say so (`OUTPUT`,
 *  `RETURNING`), or are conditional (CQL's `IF`, which answers whether it
 *  applied). Triggers that return rows can't be seen here. */
function writeRows(st: string): 'none' | 'unknown' {
  return topWords(st).some((x) => x.w === 'output' || x.w === 'returning' || x.w === 'if') ? 'unknown' : 'none';
}

/** T-SQL session options that change neither what runs nor what comes
 *  back. */
const QUIET_OPTIONS = /^set\s+(?:nocount|xact_abort|ansi_nulls|ansi_padding|ansi_warnings|arithabort|quoted_identifier|concat_null_yields_null|numeric_roundabort|dateformat|datefirst|language|lock_timeout|deadlock_priority|transaction\s+isolation\s+level|implicit_transactions|rowcount)\b/i;

/**
 * What a statement of a batch (or of a script run whole) returns, by an
 * allow-list; when in doubt, `unknown`, and its batch isn't edited:
 * - `rows`: a plain query (SELECT, or WITH … SELECT), without INTO or a
 *   variable assigned;
 * - `none`: one known to return no rows: in T-SQL, DECLARE, `SET @x = …`
 *   and the session options in `QUIET_OPTIONS`, PRINT, OPEN / CLOSE /
 *   DEALLOCATE; anywhere, USE, INSERT / UPDATE / DELETE without OUTPUT or
 *   RETURNING, CREATE / ALTER / DROP / TRUNCATE of anything but code,
 *   SELECT … INTO, transactions;
 * - `unknown`: anything else (a procedure, a bare name, a cursor's FETCH,
 *   DBCC, RECEIVE, MERGE, control flow, a routine's body, another SET, a
 *   scripting variable, two statements without `;` between them).
 */
function statementRows(st: string, dialect: string): 'rows' | 'none' | 'unknown' {
  const s = st.trim();
  const tsql = dialect === 'mssql' || dialect === 'sybase';
  if (merged(s)) return 'unknown';
  if (/^\(*\s*select\b/i.test(s)) return selectRows(s);
  if (/^with\b/i.test(s)) {
    const main = topWords(s).find((x) => x.at > 0 && /^(select|insert|update|delete)$/.test(x.w));
    if (!main) return 'unknown';
    const rest = s.slice(main.at);
    return main.w === 'select' ? selectRows(rest) : writeRows(rest);
  }
  if (/^(insert|update|delete)\b/i.test(s)) return writeRows(s);
  if (/^(create|alter)\s+(?:or\s+(?:replace|alter)\s+)?(?:procedure|proc|function|trigger|view|package|type\s+body)\b/i.test(s)) return 'unknown';
  if (/^(create|alter|drop|truncate|use|commit|rollback|savepoint|go)\b/i.test(s)) return 'none';
  if (/^(begin\s+(tran|transaction)|start\s+transaction)\b/i.test(s)) return 'none';
  if (tsql) {
    if (/^set\s+@/i.test(s) || QUIET_OPTIONS.test(s)) return 'none';
    if (/^(declare|print|open|close|deallocate)\b/i.test(s)) return 'none';
  }
  return 'unknown';
}

/** A batch separator line (T-SQL's `GO`). */
const GO_LINE = /^[ \t]*go(?:[ \t]+\d+)?[ \t]*;?[ \t]*$/gim;

/**
 * Where result `index` of a run came from in its `script`, for `inferTarget`
 * and `inferColumnSources`: the text of its statement (`pos` 0, `anchored`),
 * or why that can't be told, and then editing that result is refused.
 * - Statement by statement (`mode` 'per_statement'), and MongoDB's and
 *   Weaviate's statements, which their drivers place: the statement at the
 *   result's place (`offset`), never a count of queries, which a failed
 *   statement or a procedure's rows would shift.
 * - A batch (its results share the batch's place) or a script run whole
 *   (no places): its results map to its queries in order only when every
 *   statement in it is a plain query or one known to return no rows
 *   (`statementRows`), the counts match, and the run had no error.
 */
export function resultStatement(
  script: string,
  results: { columns: unknown[]; offset?: number | null }[],
  index: number,
  language: string,
  dialect = '',
  errors: { offset?: number | null }[] = [],
  mode: ScriptMode = 'whole',
): { script: string; pos: number; anchored: boolean } | { reason: string } {
  const unknown = { reason: t('core:gridEdit.resultUnknown') };
  const r = results[index];
  if (!r || !r.columns.length) return unknown;
  const sets = results.filter((x) => x.columns.length);
  const at = r.offset;
  const placed = at != null && at >= 0 && at <= script.length;
  const same = placed ? sets.filter((x) => x.offset === at) : [];
  if (language !== 'sql' && language !== 'cql') {
    if (placed) return same.length === 1 ? { script: script.slice(at), pos: 0, anchored: true } : unknown;
    if (errors.length || sets.length !== 1) return unknown;
    const queries = language === 'json'
      ? (script.match(new RegExp(FIND_CALL, 'gu'))?.length ?? 0) + (script.match(new RegExp(FIND_DOC, 'gu'))?.length ?? 0)
      : script.split(/\n\s*\n/).filter((u) => u.trim()).length;
    return queries === 1 ? { script, pos: 0, anchored: false } : unknown;
  }
  if (placed && mode === 'per_statement') {
    // One statement, one result: several are a procedure's, not a query's.
    return same.length === 1 ? { script: statements(script.slice(at), dialect)[0] ?? '', pos: 0, anchored: true } : unknown;
  }
  if (errors.length) return unknown;
  let text = script;
  let mine = sets;
  if (placed) {
    // The batch: up to the next place a result or an error has, or its GO.
    const ends = [...results, ...errors].map((x) => x.offset).filter((o): o is number => o != null && o > at);
    let end = ends.length ? Math.min(...ends) : script.length;
    if (dialect === 'mssql' || dialect === 'sybase') {
      GO_LINE.lastIndex = at;
      const go = GO_LINE.exec(script);
      if (go && go.index < end) end = go.index;
    }
    text = script.slice(at, end);
    mine = same;
  } else if (sets.some((x) => x.offset != null)) {
    return unknown;
  }
  const stmts = statements(text, dialect);
  const kinds = stmts.map((st) => statementRows(st, dialect));
  if (kinds.includes('unknown')) return unknown;
  const queries = stmts.filter((_, i) => kinds[i] === 'rows');
  const k = mine.indexOf(r);
  if (queries.length !== mine.length || k < 0) return unknown;
  return { script: queries[k], pos: 0, anchored: true };
}

/** The SELECT (or WITH) behind the script's `resultIndex`-th result. */
function pickSelect(script: string, resultIndex: number, dialect: string): string | undefined {
  const selects = statements(script, dialect).filter((s) => /^\(?\s*(select|with)\b/i.test(s));
  return selects[resultIndex] ?? (selects.length === 1 ? selects[0] : undefined);
}

/** Splits on commas outside parentheses and quotes. */
function topLevelItems(list: string): string[] {
  const out: string[] = [];
  let cur = '';
  let depth = 0;
  let q: string | null = null;
  for (const ch of list) {
    if (q) { cur += ch; if (ch === q) q = null; continue; }
    if (ch === "'" || ch === '"' || ch === '`' || ch === '[') { q = ch === '[' ? ']' : ch; cur += ch; continue; }
    if (ch === '(') depth++;
    if (ch === ')') depth--;
    if (ch === ',' && depth === 0) { out.push(cur.trim()); cur = ''; continue; }
    cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

/** Where the statement's own FROM is (not a subquery's), or -1. */
function topLevelFrom(st: string): number {
  let depth = 0;
  let q: string | null = null;
  for (let i = 0; i < st.length; i++) {
    const ch = st[i];
    if (q) { if (ch === q) q = null; continue; }
    if (ch === "'" || ch === '"' || ch === '`' || ch === '[') { q = ch === '[' ? ']' : ch; continue; }
    if (ch === '(') depth++;
    else if (ch === ')') depth--;
    else if (depth === 0 && /^from\s/i.test(st.slice(i, i + 5)) && !/[\p{L}\p{N}_$#@]/u.test(st[i - 1] ?? ' ')) return i;
  }
  return -1;
}

const COLUMN_ITEM = new RegExp(String.raw`^(${IDENT}(?:\s*\.\s*${IDENT}){0,3})(?:\s+(?:as\s+)?(${IDENT}))?$`, 'iu');

/**
 * Which column of the table `inferTarget` found each result column is, for
 * the same statement: `*` keeps every name, a plain column (qualified or
 * not, with or without an alias) is that column, and an expression is none.
 * A name that could be two things (`*` and an alias of the same name) is
 * none too. Returns null when the statement can't be read.
 */
export function inferColumnSources(script: string, resultIndex: number, dialect = ''): ((name: string) => string | null) | null {
  const st = pickSelect(script, resultIndex, dialect);
  if (!st) return null;
  const head = /^\(?\s*select\s+(?:all\s+)?(?:top\s*(?:\(\s*\d+\s*\)|\d+)(?:\s+percent)?\s+)?/i.exec(st);
  const from = topLevelFrom(st);
  if (!head || from < head[0].length) return null;
  let star = false;
  const named = new Map<string, string | null>();
  // Unquoted names may come back folded (PostgreSQL lowercases them).
  const put = (name: string, column: string | null) => {
    const k = name.toLowerCase();
    named.set(k, named.has(k) ? null : column);
  };
  for (const item of topLevelItems(st.slice(head[0].length, from))) {
    if (/^(?:(?:"[^"]+"|\[[^\]]+\]|`[^`]+`|[\p{L}_][\p{L}\p{N}_$#@]*)\s*\.\s*)*\*$/u.test(item)) { star = true; continue; }
    const m = COLUMN_ITEM.exec(item);
    if (m && !/^(as|from)$/i.test(m[2] ?? '')) {
      const parts = m[1].split(/\s*\.\s*/);
      const column = unquote(parts[parts.length - 1]);
      put(m[2] ? unquote(m[2]) : column, column);
      continue;
    }
    // An expression: only its alias is known, and it is no column.
    const alias = new RegExp(String.raw`\bas\s+(${IDENT})$`, 'iu').exec(item);
    if (alias) put(unquote(alias[1]), null);
  }
  return (name) => {
    const k = name.toLowerCase();
    if (named.has(k)) return star ? null : named.get(k)!;
    return star ? name : null;
  };
}

/**
 * How to identify rows of `target` given the result's `columns`: its primary
 * key (it has to be in the result), `_id` for documents, or else every
 * column.
 */
export async function resolveEditing(connectionId: string, database: string, target: ObjectRef, columns: string[]): Promise<EditSetup | string> {
  const conns = useConnectionsStore();
  // Looked up by name (what's known, else the server), not by reading the
  // whole database.
  const found = await conns.findObject(connectionId, database, target.schema || null, target.name);
  const ref: ObjectRef = found ? { kind: found.kind, schema: found.schema, name: found.name } : target;
  const cols = await conns.loadColumns(connectionId, database, { ...ref, parent: found?.parent ?? null });
  const identity = cols.filter((c) => c.auto_increment).map((c) => c.name);
  const vectorKey = !!conns.driverOf(connectionId)?.vector_is_key;
  let pk = cols.filter((c) => c.primary_key).map((c) => c.name);
  if (!pk.length && columns.includes('_id')) pk = ['_id'];
  if (pk.length) {
    const missing = pk.filter((k) => !columns.includes(k));
    if (missing.length) return t('core:gridEdit.missingKey', { columns: missing.join(', ') });
    return { target: ref, keyColumns: pk, all: false, note: null, identity, vectorKey };
  }
  return {
    target: ref,
    keyColumns: columns,
    all: true,
    note: t('core:gridEdit.noPrimaryKey'),
    identity,
    vectorKey,
  };
}

/** What the user typed as a value of the column's type. */
export function coerce(original: Cell, text: string): Cell {
  const t = text.trim();
  if (typeof original === 'number' && t !== '' && !Number.isNaN(Number(t))) return Number(t);
  if (typeof original === 'boolean') {
    if (/^(true|verdadero|1|sí|si)$/i.test(t)) return true;
    if (/^(false|falso|0|no)$/i.test(t)) return false;
  }
  return text;
}

export function sameValue(a: Cell, b: Cell) {
  return a === b || (a !== null && b !== null && String(a) === String(b) && typeof a === typeof b);
}

/** Column types whose values can't be matched with `=` in a WHERE, or come
 *  cut (binary is shown as `0x…` hex, up to 1 KiB): binary, LOBs, XML,
 *  spatial (and vectors: `comparableType`). SQL Server's and SAP ASE's legacy `text`, and their
 *  `timestamp` (rowversion), can't be compared either. Only the column's type decides: a text value that
 *  reads like hex (`'0xAB'`) is still compared, or the WHERE would match
 *  more rows than the one edited. */
const UNCOMPARABLE = /blob|binary|bytea|^bytes\b|^byte$|bindata|bytearray|octets|image|clob|ntext|xml|geometry|geography|^raw$|long raw|hierarchyid|sql_variant/i;

/** Whether a WHERE can match the column's values with `=`. Never a vector
 *  column (the driver's mark, or a vector type name): engines compare them
 *  approximately or not at all, and their text isn't the stored value.
 *  `driverId` tells SAP ASE from SAP SQL Anywhere, which share the
 *  `sybase` dialect (completionMeta.rowversionTimestamp). */
export function comparableType(col: ResultColumn | undefined, dialect: string, driverId = '') {
  if (vectorMeta(col)) return false;
  const ty = col?.type_name ?? '';
  if (UNCOMPARABLE.test(ty)) return false;
  // SQL Server's and ASE's `timestamp` is rowversion (binary); SQL
  // Anywhere's is a date.
  if (/^(timestamp|rowversion)$/i.test(ty)) return !rowversionTimestamp(dialect, driverId);
  return !((dialect === 'mssql' || dialect === 'sybase') && /^text$/i.test(ty));
}

/** Columns left out of an all-columns WHERE (their values can't be
 *  compared): exactly the ones `rowKey` leaves out. */
export function skippedKeyColumns(columns: ResultColumn[], setup: EditSetup, dialect: string, driverId = ''): string[] {
  if (!setup.all) return [];
  const byName = new Map(columns.map((c) => [c.name, c]));
  return setup.keyColumns.filter((k) => !comparableType(byName.get(k), dialect, driverId));
}

/** Whether `x` is one float32 exactly: its whole value, or the shortest
 *  text that reads back as it (what a float32 engine prints). */
function float32Exact(x: number) {
  const f = Math.fround(x);
  if (f === x) return true;
  for (let p = 1; p <= 9; p++) {
    const n = Number(f.toPrecision(p));
    if (Math.fround(n) === f) return n === x;
  }
  return false;
}

/** A primary key's vector cell as the numbers that find its row, where the
 *  driver keys each row by its vector (`setup.vectorKey`): a dense float32
 *  vector whose every number is one float32 exactly, so the driver sends
 *  the very value stored. `null` when it isn't one. */
function identityVector(col: ResultColumn | undefined, v: Cell, setup: EditSetup): number[] | null {
  const meta = vectorMeta(col);
  if (setup.all || !setup.vectorKey || !isDense(meta) || (meta.element ?? 'f32') !== 'f32') return null;
  const nums = parseVector(v);
  return nums?.length && nums.every(float32Exact) ? nums : null;
}

/** A field name JavaScript puts before the others in an object. */
const INDEX_NAME = /^(0|[1-9]\d*)$/;

/** Whether a document (at any depth) has a field JavaScript reorders. */
function reordered(v: unknown): boolean {
  const stack = [v];
  while (stack.length) {
    const x = stack.pop();
    if (Array.isArray(x)) stack.push(...x);
    else if (x && typeof x === 'object') {
      for (const [k, y] of Object.entries(x)) {
        if (INDEX_NAME.test(k)) return true;
        stack.push(y);
      }
    }
  }
  return false;
}

/** The exact key values the driver gave for a result's row
 *  (`StatementResult.row_keys`, by the row: see ResultsPane), column →
 *  value; none for most rows and results. */
export type ExactKeys = (row: Cell[]) => Record<string, unknown> | null | undefined;

/** A key column's value for the driver, or why the row can't be found by it. */
export type KeyCell = { value: KeyValue } | { reason: 'keyFieldOrder' };

/**
 * The value of key column `k` that finds the row: the driver's exact value
 * where it gave one (MongoDB's compound `_id`, which the cell shows as
 * relaxed JSON: an ObjectId as its hex), else the cell as it is. The text
 * alone never makes a document, so a string `_id` that reads like one stays
 * a string, and only the drivers that give exact keys are concerned. A
 * document with numeric field names can't be sent: JavaScript moved them
 * first when it read the key, and MongoDB matches a document's fields in
 * order (`keyFieldOrder`).
 */
export function keyCell(k: string, v: Cell, exact: Record<string, unknown> | null | undefined): KeyCell {
  if (!exact || !Object.hasOwn(exact, k)) return { value: v };
  const x = exact[k];
  if (reordered(x)) return { reason: 'keyFieldOrder' };
  return { value: x as KeyValue };
}

/**
 * How the WHERE finds a row: its key values (NULLs stay NULL: the driver
 * writes `IS NULL`; the driver's exact value where it gave one, see
 * `keyCell`). With every column as the key, binary and large values are
 * left out; a primary key with one of them can't identify the row (throws,
 * with the reason), except a vector where the driver keys each row by it
 * (Ahnlich): it goes as its numbers.
 */
export function rowKey(columns: ResultColumn[], row: Cell[], setup: EditSetup, dialect = '', driverId = '', exactKeys?: ExactKeys): [string, KeyValue][] {
  const names = columns.map((c) => c.name);
  const exact = exactKeys?.(row);
  const key: [string, KeyValue][] = [];
  for (const k of setup.keyColumns) {
    const i = names.indexOf(k);
    const v = row[i] ?? null;
    if (exact && Object.hasOwn(exact, k)) {
      const cell = keyCell(k, v, exact);
      if ('reason' in cell) throw new Error(t(`core:gridEdit.${cell.reason}`, { column: k }));
      key.push([k, cell.value]);
      continue;
    }
    const vector = identityVector(columns[i], v, setup);
    if (comparableType(columns[i], dialect, driverId)) key.push([k, v]);
    else if (vector) key.push([k, vector]);
    else if (!setup.all) throw new Error(t('core:gridEdit.keyNotComparable', { column: k }));
  }
  if (!key.length) throw new Error(t('core:gridEdit.noComparableColumns'));
  return key;
}

/** The names of `cells`' columns holding bytes the user gave as such. */
function bytesNames(columns: ResultColumn[], cells: Record<number, Cell>, bytesOf: BytesOf): string[] {
  const marked = bytesOf(cells);
  if (!marked?.size) return [];
  return Object.keys(cells)
    .map(Number)
    .filter((c) => marked.has(c) && columns[c] !== undefined)
    .map((c) => columns[c].name);
}

/** The edits as changes: key = original key values (the driver's exact
 *  ones where it gave them, `exactKeys`), set = new values (a vector's as
 *  its numbers, in `row` too), binary = the set columns holding bytes the
 *  user gave as such (`bytesOf`). Rows in `skip` (marked for deletion) are
 *  left out. */
export function buildChanges(columns: ResultColumn[], rows: Cell[][], edits: Edits, setup: EditSetup, dialect = '', skip: Set<number> = new Set(), driverId = '', bytesOf: BytesOf = () => undefined, exactKeys?: ExactKeys): RowChange[] {
  const names = columns.map((c) => c.name);
  const metas = columns.map(vectorMeta);
  return Object.entries(edits)
    .filter(([r]) => !skip.has(Number(r)))
    .map(([r, cells]) => {
      const row = rows[Number(r)];
      const set = Object.entries(cells).map(([c, v]) => [names[Number(c)], scriptValue(metas[Number(c)], v)] as [string, ScriptValue]);
      const binary = bytesNames(columns, cells, bytesOf);
      return {
        key: rowKey(columns, row, setup, dialect, driverId, exactKeys),
        set,
        row: names.map((c, i) => [c, scriptValue(metas[i], row[i] ?? null)] as [string, ScriptValue]),
        ...(binary.length ? { binary } : {}),
      };
    })
    .filter((c) => c.set.length);
}

/** Rows added in the grid as new rows: only the cells the user set (an
 *  untouched cell takes the column's default; a vector goes as its
 *  numbers). Rows with nothing set are left out. */
export function buildInserts(columns: ResultColumn[], added: Record<number, Cell>[]): NewRow[] {
  const metas = columns.map(vectorMeta);
  return added
    .map((cells) => Object.entries(cells)
      .map(([c, v]) => [columns[Number(c)]?.name, scriptValue(metas[Number(c)], v)] as [string, ScriptValue])
      .filter(([n]) => n !== undefined))
    .filter((r) => r.length);
}

/** For each row `buildInserts` gives, in its order, the columns holding
 *  bytes the user gave as such (`bytesOf`): a file loaded into the cell. */
export function buildInsertBytes(columns: ResultColumn[], added: Record<number, Cell>[], bytesOf: BytesOf): string[][] {
  return added
    .filter((cells) => Object.keys(cells).some((c) => columns[Number(c)] !== undefined))
    .map((cells) => bytesNames(columns, cells, bytesOf));
}

/** What the user typed in a new row's cell, as a value of the column's type
 *  (a new row has no original value to take the type from). A vector's text
 *  stays text: the grid checks it (`checkVector`), and the scripts get its
 *  numbers. */
export function coerceNew(typeName: string, text: string): Cell {
  const v = text.trim();
  const ty = typeName.toLowerCase();
  if (isDense(vectorMeta({ type_name: typeName }))) return text;
  if (/^(bit|bool|boolean)\b/.test(ty)) {
    if (/^(true|verdadero|1|sí|si)$/i.test(v)) return true;
    if (/^(false|falso|0|no)$/i.test(v)) return false;
  }
  if (/(int|dec|numeric|number|float|double|real|money|serial)/.test(ty) && v !== '' && !Number.isNaN(Number(v))) return Number(v);
  return text;
}
