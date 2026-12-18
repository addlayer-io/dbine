// The engine's functions in the editor's completion (issue #97), kept apart
// from CodeEditor.vue so where each one goes can be tested without a
// browser. The catalog comes from the driver (`Session::function_catalog`):
// SQL functions, or what plays their part in the language (Redis and etcd
// commands, MongoDB and CouchDB operators, Solr function queries, Cypher and
// Flux functions). Only the editor's language, its dialect and the entries'
// kinds decide where they are offered, never the engine.
//
// - **SQL-like languages** (SQL, CQL, PartiQL, N1QL…), **Cypher**, **Flux**
//   and **DAX**:
//   - scalar, aggregate and window functions where an expression starts:
//     after SELECT, WHERE, ON, BY, THEN…, an operator, `(` or a comma (not in
//     a column or parameter list being defined, not inside a Cypher map or
//     a Flux call, whose next word is a key). Never in a string or a comment,
//     where a name goes (an alias, after AS, a table's name after INTO), after
//     a whole expression (where a clause keyword goes), nor after a dot,
//     unless the name before it is the functions' schema or package
//     (`strings.`, `sales.`, `apoc.coll.`).
//   - table functions where a table goes: after FROM, JOIN, LATERAL, APPLY,
//     `TABLE(` or a comma in a FROM list.
//   - a function in a schema or package is offered by its whole name too
//     (`strings.toUpper`).
//   - picking one inserts `name()` with the cursor between the parentheses
//     (just the name when a `(` follows already). Keywords that name a
//     function the list offers are left out of it (CodeEditor), and
//     functions rank above keywords.
//   Cypher, Flux and DAX have no grammar in the editor: strings and comments
//   are found by a lexical scan with the same rules.
//   DAX (Power BI): every kind wherever an expression starts (a table
//   function goes in any argument, DAX has no FROM): after EVALUATE, RETURN,
//   IN, NOT, ORDER BY, START AT, `=`, an operator, `(`, `{` or a comma; never
//   inside a 'table name' or a [column], nor where a name is given (after
//   VAR, MEASURE, TABLE…, and in a user-defined function's parameter list,
//   `FUNCTION f = (a : SCALAR, b`). Names are whole with their dots
//   (`INFO.VIEW.TABLES`, `STDEVX.S`).
// - **Redis and etcd**: the commands, as the first word of a line, and a
//   container's subcommands after it (`CLIENT ` → `CLIENT KILL`). Picking
//   one inserts `NAME `.
// - **JSON** (MongoDB, CouchDB, Solr…): operators at a key that starts with
//   `$`, quoted or bare (the MongoDB shell's unquoted keys); a `$` value is
//   a field path or a variable (`"$total"`, `"$$ROOT"`), never an operator.
//   The function kinds inside string values when the catalog has no
//   operators (Solr's function queries; with operators, string values are
//   data); and, outside strings, after a dot that follows a name, `)` or `]`
//   (not a number's), the scalar entries (the MongoDB shell's methods:
//   `db.orders.find`).
// - **SQL lines of a JSON console** (Elasticsearch's, OpenSearch's, Solr's:
//   a line starting with SELECT, SHOW, DESCRIBE or DESC starts a statement,
//   cut as the driver cuts it, see `consoleSqlFrom`): the entries whose
//   `language` is `sql`, by the SQL rules, with strings and comments found
//   by a lexical scan (the JSON parser doesn't read SQL; these engines
//   don't agree on a backslash in a string, see `LexRules.escapes`). Only a
//   catalog with such entries has SQL lines; on them the JSON rules don't
//   apply, and anywhere else those entries are never offered.
//
// Each keystroke where nothing fits asks again, so the code before the
// cursor is read from at most LOOK_BACK before it (at a line's start; in SQL,
// and on a long JSON line, never from inside a string or comment, as the
// syntax tree says): the cost is the same in a script of any size.
import { pickedCompletion, snippet, type Completion, type CompletionContext, type CompletionResult } from '@codemirror/autocomplete';
import { syntaxTree } from '@codemirror/language';
import type { EditorView } from '@codemirror/view';
import type { FunctionInfo, FunctionKind, Language } from '../api/types';
import type { ParamInfo } from './signatureHelp';
import { snippetField, snippetLiteral } from './snippetText';
import { inStringOrComment, isTableSlot, maskSql, parentsBefore, statementAt } from './sqlCompletion';

/** How an editor's language takes functions. */
export type FunctionFlavor = 'sql' | 'cypher' | 'flux' | 'dax' | 'json' | 'commands';
type CodeFlavor = 'sql' | 'cypher' | 'flux' | 'dax';

/** The flavor of an editor's language, or null where the catalog isn't
 *  offered this way (q merges it into its own completion: qLanguage.ts). */
export function functionFlavor(language: Language | undefined, dialect: string | undefined): FunctionFlavor | null {
  if (dialect === 'q') return null;
  switch (language ?? 'sql') {
    case 'sql':
    case 'cql': return 'sql';
    case 'cypher': return 'cypher';
    case 'flux': return 'flux';
    case 'dax': return 'dax';
    case 'json': return 'json';
    case 'redis': return 'commands';
    default: return null;
  }
}

/** Where functions rank: above keywords (CodeEditor gives those -2), with
 *  the columns of the tables the statement reads. */
export const FUNCTION_BOOST = -1;

/** How far back from the cursor the code is read. */
export const LOOK_BACK = 10_000;

// -- the index ----------------------------------------------------------------------------------
/** A name and its overloads, under the schema or package it's reached
 *  through. */
interface Group {
  name: string;
  /** `['sales']`, `['strings']`, `['apoc', 'coll']`; [] for a bare name. */
  qualifier: string[];
  entries: FunctionInfo[];
}

/** A catalog ready for completion: built once per catalog. */
export interface FunctionIndex {
  /** Scalar, aggregate and window functions. */
  expr: Group[];
  table: Group[];
  /** Procedures, offered after EXEC and CALL. */
  procs: Group[];
  /** The options where an expression starts, and where a table goes. */
  exprOptions: Completion[];
  tableOptions: Completion[];
  /** JSON, after a dot: the scalar entries by their bare name. */
  methodOptions: Completion[];
  operatorOptions: Completion[];
  commandOptions: Completion[];
  /** The text of "+N overloads". */
  overloads: (n: number) => string;
  /** The entries of another editor language, `sql` (a JSON console's SQL
   *  lines), apart: null without any. The others are the language's own. */
  sql: FunctionIndex | null;
}

/** What a function is reached through when written in code: its schema
 *  (an import path's last part: Flux's `influxdata/influxdb/schema` is
 *  `schema.`) and the namespaces in a dotted name (`apoc.coll.sum`). */
function split(f: FunctionInfo): { name: string; qualifier: string[] } {
  const schema = f.schema ? f.schema.split('/').pop()!.split('.').filter(Boolean) : [];
  const parts = f.name.split('.');
  // A name that is only dots, or ends with one, stays whole.
  const name = parts.length > 1 && parts[parts.length - 1] ? parts.pop()! : f.name;
  const inName = name === f.name ? [] : parts.filter(Boolean);
  return { name, qualifier: [...schema, ...inName] };
}

/** The entries of `kinds`, a group per name: `qualified` under their
 *  schema or package, `bare` by their last name only (methods), `raw` by
 *  their name as it is (commands such as `JSON.SET`, operators). */
function groupsOf(list: readonly FunctionInfo[], kinds: FunctionKind[], mode: 'qualified' | 'bare' | 'raw'): Group[] {
  const out = new Map<string, Group>();
  for (const f of list) {
    if (!kinds.includes(f.kind) || !f.name) continue;
    const { name, qualifier } = mode === 'raw' ? { name: f.name, qualifier: [] } : mode === 'bare' ? { name: split(f).name, qualifier: [] } : split(f);
    const key = [...qualifier, name].join('\u0000');
    const g = out.get(key);
    if (g) g.entries.push(f);
    else out.set(key, { name, qualifier, entries: [f] });
  }
  return [...out.values()];
}

const detailOf = (f: FunctionInfo) => f.args + (f.returns ? ` → ${f.returns}` : '');

function infoOf(g: Group, overloads: (n: number) => string): string {
  const description = g.entries.find((e) => e.description.trim())?.description.trim() ?? '';
  const more = g.entries.length - 1;
  return [description, more > 0 ? overloads(more) : ''].filter(Boolean).join('\n');
}

/** Picking a function: `text()` with the cursor inside, or just `text`
 *  before a `(` already there. */
export function callApply(text: string) {
  return (view: EditorView, completion: Completion, from: number, to: number) => {
    const open = view.state.sliceDoc(to, to + 1) === '(';
    view.dispatch({
      changes: { from, to, insert: open ? text : `${text}()` },
      selection: { anchor: from + text.length + 1 },
      annotations: pickedCompletion.of(completion),
      userEvent: 'input.complete',
      scrollIntoView: true,
    });
  };
}

/** Picking a command: `NAME ` (no second blank if one follows). */
export function commandApply(text: string) {
  return (view: EditorView, completion: Completion, from: number, to: number) => {
    const blank = /^[ \t]/.test(view.state.sliceDoc(to, to + 1));
    view.dispatch({
      changes: { from, to, insert: blank ? text : `${text} ` },
      selection: { anchor: from + text.length + 1 },
      annotations: pickedCompletion.of(completion),
      userEvent: 'input.complete',
      scrollIntoView: true,
    });
  };
}

function option(g: Group, label: string, overloads: (n: number) => string, apply: (text: string) => Completion['apply'], type: string, boost: number): Completion {
  const detail = detailOf(g.entries[0]);
  const info = infoOf(g, overloads);
  return { label, type, boost, ...(detail ? { detail } : {}), ...(info ? { info } : {}), apply: apply(label) };
}

const callOption = (g: Group, label: string, overloads: (n: number) => string) =>
  option(g, label, overloads, callApply, 'function', FUNCTION_BOOST);

/** Where an expression or a table starts, a function in a schema or package
 *  matches by its name (`toUp`, `st_dist`), shows whole (`strings.toUpper`)
 *  and goes in whole. */
function plainOption(g: Group, overloads: (n: number) => string): Completion {
  if (!g.qualifier.length) return callOption(g, g.name, overloads);
  const whole = [...g.qualifier, g.name].join('.');
  return { ...callOption(g, g.name, overloads), displayLabel: whole, apply: callApply(whole) };
}

/** The matched characters of an option shown whole (`displayLabel`): its
 *  name is the end of what's shown. */
export function matchShown(c: Completion, matched?: readonly number[]): readonly number[] {
  if (!matched) return [];
  const shift = c.displayLabel ? c.displayLabel.length - c.label.length : 0;
  return shift ? matched.map((p) => p + shift) : matched;
}

function buildIndex(list: readonly FunctionInfo[], overloads: (n: number) => string, sql: FunctionIndex | null, dotted = false): FunctionIndex {
  const mode = dotted ? 'raw' : 'qualified';
  const expr = groupsOf(list, ['scalar', 'aggregate', 'window'], mode);
  const table = groupsOf(list, ['table'], mode);
  return {
    expr,
    table,
    procs: groupsOf(list, ['procedure'], mode),
    exprOptions: expr.map((g) => plainOption(g, overloads)),
    tableOptions: table.map((g) => plainOption(g, overloads)),
    methodOptions: groupsOf(list, ['scalar'], 'bare').map((g) => callOption(g, g.name, overloads)),
    operatorOptions: groupsOf(list, ['operator'], 'raw').map((g) => option(g, g.name, overloads, (t) => t, 'keyword', 0)),
    commandOptions: groupsOf(list, ['command'], 'raw').map((g) => option(g, g.name, overloads, commandApply, 'function', 0)),
    overloads,
    sql,
  };
}

/** The catalog's index: the language's own entries (no `language`), and
 *  the SQL lines' (`language` `sql`) apart. An entry of any other language
 *  is never offered. `dotted`: a dot is part of a function's name, not a
 *  path to it (DAX's `INFO.VIEW.TABLES`): each name is offered whole. */
export function functionIndex(list: readonly FunctionInfo[], overloads: (n: number) => string, dotted = false): FunctionIndex {
  const own = list.filter((f) => !f.language);
  const sql = list.filter((f) => f.language === 'sql');
  return buildIndex(own, overloads, sql.length ? buildIndex(sql, overloads, null) : null, dotted);
}

/** The JSON rules have something to offer. */
const jsonOffers = (index: FunctionIndex) => index.operatorOptions.length > 0 || index.exprOptions.length > 0;
const codeOffers = (index: FunctionIndex) => index.exprOptions.length > 0 || index.tableOptions.length > 0;

/** The catalog has something the language takes: one without (an engine
 *  without a catalog, an Elasticsearch without SQL) reads nothing at all.
 *  JSON takes the SQL lines' entries too. */
export function offersAny(index: FunctionIndex, flavor: FunctionFlavor): boolean {
  switch (flavor) {
    case 'commands': return index.commandOptions.length > 0;
    case 'json': return jsonOffers(index) || (!!index.sql && codeOffers(index.sql));
    default: return codeOffers(index);
  }
}

/** The groups reached through `parents` (`a.b.` before the cursor): those
 *  whose qualifier ends the path (`db.sales.` → `sales`), labeled by name,
 *  and, when `deeper`, those whose qualifier goes on from it (`apoc.` →
 *  `coll.sum`). */
function qualifiedOptions(groups: Group[], parents: string[], overloads: (n: number) => string, deeper = true): Completion[] {
  const typed = parents.map((p) => p.toLowerCase());
  const out: Completion[] = [];
  for (const g of groups) {
    if (!g.qualifier.length) continue;
    const q = g.qualifier.map((p) => p.toLowerCase());
    let rest: string[] | null = null;
    if (typed.length >= q.length && q.every((p, i) => p === typed[typed.length - q.length + i])) rest = [];
    else if (deeper && typed.length < q.length && typed.every((p, i) => p === q[i])) rest = g.qualifier.slice(typed.length);
    if (rest) out.push(callOption(g, [...rest, g.name].join('.'), overloads));
  }
  return out;
}

// -- strings and comments without a grammar (Cypher, Flux, JSON, a console's SQL) ---------------
interface LexRules {
  /** `/* … *\/` comments. */
  block: boolean;
  /** What starts a comment to the line's end: `//` (the default), SQL's
   *  `--`, or several (DAX takes both). */
  line?: string | string[];
  quotes: string;
  /** The quotes of `quotes` whose run ends at the line's end (DAX's
   *  'table names'). */
  oneLineQuotes?: string;
  /** `[…]` is a name, masked like a string, a `]` inside doubled; it ends
   *  at the line's end (DAX's columns and measures). */
  brackets?: boolean;
  /** A backslash escapes the next character in a string (true, the
   *  default); SQL doubles its quotes instead (false). `'quote'`: the SQL
   *  lines of a JSON console, where Elasticsearch takes a backslash as
   *  itself (`'C:\'` ends at its quote) and OpenSearch's and Open Distro's
   *  SQL as an escape (`'it\'s'`). The editor doesn't know the engine (the
   *  three share the language and an empty dialect), so a backslash escapes
   *  only a quote that a letter or digit follows, which reads both right;
   *  only an OpenSearch string with an escaped quote that no letter or digit
   *  follows (`'say \'hi\' now'`) is misread, the rest of its statement
   *  then taken as a string. */
  escapes?: boolean | 'quote';
  /** Strings end at the line's end (JSON). */
  oneLine: boolean;
  /** `/…/` regex literals (the MongoDB shell's, Flux's). */
  regex: boolean;
}
const LEX: Record<'cypher' | 'flux' | 'dax' | 'json' | 'sql', LexRules> = {
  cypher: { block: true, quotes: `'"\``, oneLine: false, regex: false },
  flux: { block: false, quotes: '"', oneLine: false, regex: true },
  json: { block: true, quotes: `"'`, oneLine: true, regex: true },
  // The SQL lines of a JSON console: strings, quoted names, `--` and `/* */`.
  sql: { block: true, line: '--', quotes: `'"\``, escapes: 'quote', oneLine: false, regex: false },
  // "strings" (across lines), 'table names' and [columns] (one line each),
  // a closing character doubled inside; `//`, `--` and `/* */` comments.
  dax: { block: true, line: ['//', '--'], quotes: `"'`, escapes: false, oneLine: false, oneLineQuotes: "'", brackets: true, regex: false },
};

/** Where a lexical scan of a text ended: `masked` is the text with the
 *  insides of strings and comments blanked (same length, quotes kept). */
export interface Scan {
  masked: string;
  inside: 'code' | 'string' | 'comment';
  /** Inside a string: its quote (`/` for a regex) and where it opened. */
  quote: string;
  stringStart: number;
}

const blank = (s: string) => s.replace(/[^\n]/g, ' ');

export function scanCode(text: string, rules: LexRules): Scan {
  const out: string[] = [];
  const n = text.length;
  let lastCode = '';
  let i = 0;
  const end = (inside: Scan['inside'], quote = '', stringStart = -1): Scan => ({ masked: out.join(''), inside, quote, stringStart });
  const lines = Array.isArray(rules.line) ? rules.line : [rules.line ?? '//'];
  const escapes = rules.escapes ?? true;
  /** How far a string's character at `j` (closed by `q`) goes. */
  const step = (j: number, q: string) => {
    if (text[j] !== '\\' || !escapes) return 1;
    if (escapes === true) return 2;
    return text[j + 1] === q && /[\p{L}\p{N}]/u.test(text[j + 2] ?? '') ? 2 : 1;
  };
  while (i < n) {
    const c = text[i];
    const two = text.slice(i, i + 2);
    const lineComment = lines.includes(two);
    if (lineComment || (rules.block && two === '/*')) {
      const close = lineComment ? text.indexOf('\n', i) : text.indexOf('*/', i + 2);
      if (close < 0) { out.push(blank(text.slice(i))); return end('comment'); }
      const to = lineComment ? close : close + 2;
      out.push(blank(text.slice(i, to)));
      i = to;
      continue;
    }
    if (rules.brackets && c === '[') {
      let j = i + 1;
      while (j < n && text[j] !== '\n' && !(text[j] === ']' && text[j + 1] !== ']')) j += text[j] === ']' ? 2 : 1;
      if (j >= n) { out.push(c + blank(text.slice(i + 1))); return end('string', c, i); }
      out.push(c + blank(text.slice(i + 1, j)) + (text[j] === ']' ? ']' : ''));
      lastCode = ']';
      i = text[j] === ']' ? j + 1 : j;
      continue;
    }
    const regex = rules.regex && c === '/' && (lastCode === '' || /[(,:=[!&|?{};~]/.test(lastCode));
    if (rules.quotes.includes(c) || regex) {
      const oneLine = rules.oneLine || regex || (rules.oneLineQuotes ?? '').includes(c);
      let j = i + 1;
      while (j < n && text[j] !== c && !(oneLine && text[j] === '\n')) j += step(j, c);
      if (j >= n) { out.push(c + blank(text.slice(i + 1))); return end('string', c, i); }
      if (text[j] === '\n') {
        // An unclosed string ends with its line; a `/` that opens no regex is a `/`.
        out.push(regex ? c : c + blank(text.slice(i + 1, j)));
        if (regex) lastCode = c;
        i = regex ? i + 1 : j;
        continue;
      }
      out.push(c + blank(text.slice(i + 1, j)) + c);
      lastCode = c;
      i = j + 1;
      continue;
    }
    out.push(c);
    if (!/\s/.test(c)) lastCode = c;
    i++;
  }
  return end('code');
}

// -- what's read before the cursor ---------------------------------------------------------------
/** `from`, or where the token of the syntax tree it falls inside ends, if
 *  it's one of `tokens` (a string, a comment); null while the tree isn't
 *  parsed that far (the editor parses up to what it shows, past the cursor). */
function outOf(ctx: CompletionContext, from: number, end: number, tokens: RegExp): number | null {
  const tree = syntaxTree(ctx.state);
  if (tree.length < end) return null;
  const node = tree.resolveInner(from, 1);
  return tokens.test(node.name) && node.from < from ? Math.min(node.to, end) : from;
}
const SQL_TOKENS = /String|Comment|QuotedIdentifier/;
/** JSON's strings, as values and as keys. */
const JSON_TOKENS = /String|PropertyName/;

/** Where reading the code before `end` starts: at the start of the line
 *  LOOK_BACK before it (a one-line string or a `//` comment is read whole;
 *  a string or block comment spanning lines that opened before that line
 *  isn't seen). On a line longer than that (minified JSON), from LOOK_BACK
 *  before, out of the string `tokens` of the syntax tree say it's in. */
function readFrom(ctx: CompletionContext, end: number, tokens?: RegExp): number {
  if (end <= LOOK_BACK) return 0;
  const from = end - LOOK_BACK;
  const line = ctx.state.doc.lineAt(from);
  return (tokens && from - line.from > LOOK_BACK ? outOf(ctx, from, end, tokens) : null) ?? line.from;
}

/** SQL: from LOOK_BACK before `end`, never from inside a string, a comment
 *  or a quoted name (the syntax tree says where they end; without it, from
 *  the start). */
function sqlReadFrom(ctx: CompletionContext, end: number): number {
  return end <= LOOK_BACK ? 0 : outOf(ctx, end - LOOK_BACK, end, SQL_TOKENS) ?? 0;
}

/** Nothing typed and not asked for: only right after a dot (`sales.`) is
 *  there something to offer. */
function idle(ctx: CompletionContext, from: number, typed: string): boolean {
  return !typed && !ctx.explicit && !/\.\s*$/.test(ctx.state.sliceDoc(Math.max(0, from - 100), from));
}

// -- SQL, Cypher, Flux ---------------------------------------------------------------------------
/** An identifier, bare or quoted ([x], "x", `x`). */
const ID = String.raw`(?:[\w$#]+|\[[^\]\n]+\]|"[^"\n]+"|\x60[^\x60\n]+\x60)`;
/** `a.b.` at the end of a text. */
const QUALIFIER_BEFORE = new RegExp(String.raw`(?:${ID}\s*\.\s*)+$`);
const PATH = String.raw`${ID}(?:\s*\.\s*${ID})*`;

/** The words after which an expression starts. */
const OPENERS: Record<CodeFlavor, Set<string>> = {
  // DAX: `ORDER BY` and `START AT` items are expressions; after VAR,
  // MEASURE, COLUMN, TABLE or FUNCTION a name is given instead.
  dax: new Set('evaluate return in not by at'.split(' ')),
  sql: new Set(
    'select distinct where and or not xor on having qualify by when then else case like ilike rlike regexp between in returning return if elseif elsif while print default div mod'.split(' '),
  ),
  cypher: new Set('return with where and or xor not when then else case in unwind distinct by contains'.split(' ')),
  flux: new Set('return and or not if then else'.split(' ')),
};

/** A word right after these is a parameter, a variable or a label, never a
 *  function: T-SQL `@x`, `:bind`, `::type`, Cypher `$param`, `(n:Label)`. */
const ADJACENT: Record<CodeFlavor, RegExp> = { sql: /[@:]$/, cypher: /[$:]$/, flux: /(?!)/, dax: /(?!)/ };

/** Before a `(` in SQL, a list of names being defined or listed, not
 *  expressions: `CREATE TABLE t (`, `INSERT INTO t (`, `USING (`,
 *  `PRIMARY KEY (`. */
const NAME_LIST_HEAD = String.raw`\b(?:table|into|view|index|type|function|procedure|trigger)\s+(?:if\s+(?:not\s+)?exists\s+)?${PATH}|\breferences\s+${PATH}|\b(?:using|key|unique)`;
/** The items after a comma in those lists are names too. */
const SQL_NAME_LIST = new RegExp(String.raw`(?:${NAME_LIST_HEAD})\s*$`, 'i');
/** Right after `(`, a window's `OVER (` too (PARTITION BY, ORDER BY or a
 *  window's name come first); the items of its lists are expressions. */
const SQL_NAME_LIST_OPEN = new RegExp(String.raw`(?:${NAME_LIST_HEAD}|\bover)\s*$`, 'i');
/** DAX: what comes before a user-defined function's parameter list. */
const DAX_PARAMS_HEAD = /\bfunction\s+[\w.]+\s*=\s*$/i;

/** The innermost bracket still open at the end of `text`: its index and
 *  character, or null. */
function openBracket(text: string): { at: number; ch: string } | null {
  const stack: { at: number; ch: string }[] = [];
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '(' || c === '[' || c === '{') stack.push({ at: i, ch: c });
    else if (c === ')' || c === ']' || c === '}') stack.pop();
  }
  return stack[stack.length - 1] ?? null;
}

/** Where a table goes in SQL: `function` (a table function fits: FROM,
 *  JOIN, LATERAL, APPLY, `TABLE(`, a comma in a FROM list), `name` (only a
 *  table's name: INTO, UPDATE, TABLE), or null. */
export function tableSlotKind(before: string): 'function' | 'name' | null {
  if (/\b(?:into|update|table)\s+$/i.test(before)) return 'name';
  if (isTableSlot(before) || /\b(?:lateral|apply)\s+$/i.test(before) || /\btable\s*\(\s*$/i.test(before)) return 'function';
  return null;
}

/** An expression starts after `before` (the code before the word, strings
 *  and comments blanked, from the statement's start). */
export function exprSlot(before: string, flavor: CodeFlavor): boolean {
  // trimEnd, not `/\s+$/`: that one backtracks over every run of blanks
  // (a blanked string) and costs the square of its length.
  const trimmed = before.trimEnd();
  if (!trimmed) return flavor === 'flux';
  // T-SQL's `SELECT TOP 10 |`, `SELECT TOP (5) PERCENT |`.
  if (flavor === 'sql' && /\btop\s*(?:\d+|\([^()]*\))(?:\s+percent)?(?:\s+with\s+ties)?$/i.test(trimmed)) return true;
  const last = trimmed[trimmed.length - 1];
  // Flux: a new line starts a new statement (a call, a pipe), at the top
  // level or in a function's body (`=> {`); inside a call's parameters, a
  // record or a list it's the next parameter, key or item, as on one line.
  if (flavor === 'flux' && before.slice(trimmed.length).includes('\n')) {
    const open = openBracket(trimmed);
    if (!open || (open.ch === '{' && /=>\s*$/.test(trimmed.slice(0, open.at)))) return true;
  }
  // DAX: a call's arguments and a table constructor's items are expressions;
  // a user-defined function's parameter list (`FUNCTION f = (a : SCALAR, b`)
  // takes parameter names instead.
  if (flavor === 'dax' && (last === '(' || last === '{' || last === ',')) {
    if (last === '{') return true;
    const open = openBracket(trimmed);
    return !(open?.ch === '(' && DAX_PARAMS_HEAD.test(trimmed.slice(0, open.at)));
  }
  if (last === '(') {
    const head = trimmed.slice(0, -1);
    if (flavor === 'flux') return false; // a call's first parameter name, a lambda's parameters
    if (flavor === 'cypher') {
      // A node pattern, and a path's (`MATCH p = (`): a variable or a label goes there.
      return head.trim() !== ''
        && !/(?:[-<>:,]|\b(?:match|merge|create|optional|delete|detach|remove|foreach))\s*$/i.test(head)
        && !/\b(?:match|merge|create)\s+\w+\s*=\s*$/i.test(head);
    }
    return !SQL_NAME_LIST_OPEN.test(head);
  }
  // Cypher: a relationship pattern (`-[`, `<-[`): its variable.
  if (last === '[' && flavor === 'cypher' && /[-<]\s*$/.test(trimmed.slice(0, -1))) return false;
  if (last === ',') {
    const open = openBracket(trimmed);
    if (flavor === 'flux') return open?.ch === '[';
    if (open?.ch === '{') return false; // a map's next key
    if (flavor === 'sql' && open?.ch === '(') return !SQL_NAME_LIST.test(trimmed.slice(0, open.at));
    return true;
  }
  if (last === '*') return !/(?:^|\bselect|\bdistinct|\breturn|\bwith|,|\(|\.)\s*\*$/i.test(trimmed);
  // DAX: a user-defined function's parameter type follows (`x : SCALAR`).
  if (last === ':') return flavor !== 'sql' && flavor !== 'dax';
  if ('=<>+-/%|&^~![?'.includes(last)) return true;
  const word = /[\w$#@]+$/.exec(trimmed);
  if (!word) return false;
  if (trimmed[word.index - 1] === '.') return false;
  const w = word[0].toLowerCase();
  if (/^\d/.test(w)) return false;
  if (w === 'not' && /\bis\s+not$/i.test(trimmed)) return false;
  return OPENERS[flavor].has(w);
}

// DAX's names hold dots (INFO.VIEW.TABLES): the whole name is the word.
const WORD: Record<CodeFlavor, RegExp> = { sql: /[\w$#]*$/, cypher: /\w*$/, flux: /\w*$/, dax: /[\w.]*$/ };
const VALID: Record<CodeFlavor, RegExp> = { sql: /^[\w$#]*$/, cypher: /^\w*$/, flux: /^\w*$/, dax: /^[\w.]*$/ };

function codeCompletion(ctx: CompletionContext, index: FunctionIndex, flavor: CodeFlavor, dialect: string): CompletionResult | null {
  const word = ctx.matchBefore(WORD[flavor]) ?? { from: ctx.pos, text: '' };
  // The cheap checks first: a number, or nothing typed where nothing was asked for.
  if (/^\d/.test(word.text) || idle(ctx, word.from, word.text)) return null;
  let before: string;
  if (flavor === 'sql') {
    if (inStringOrComment(ctx)) return null;
    const masked = maskSql(ctx.state.sliceDoc(sqlReadFrom(ctx, word.from), word.from), dialect);
    before = masked.slice(statementAt(masked, masked.length).from);
  } else {
    const scan = scanCode(ctx.state.sliceDoc(readFrom(ctx, word.from), word.from), LEX[flavor]);
    if (scan.inside !== 'code') return null;
    before = flavor === 'cypher' ? scan.masked.slice(scan.masked.lastIndexOf(';') + 1) : scan.masked;
  }
  return codeAt(ctx, index, flavor, word, before);
}

/** What fits where `word` is typed after `before` (the statement's code
 *  before it, strings and comments blanked). */
function codeAt(ctx: CompletionContext, index: FunctionIndex, flavor: CodeFlavor, word: { from: number; text: string }, before: string): CompletionResult | null {
  const done = (options: Completion[]): CompletionResult | null =>
    (options.length ? { from: word.from, options, validFor: VALID[flavor], getMatch: matchShown } : null);

  // After a dot: only what the name before it is the schema or package of.
  const q = QUALIFIER_BEFORE.exec(before);
  if (q) {
    const lead = before.slice(0, q.index);
    const slot = flavor === 'sql' ? tableSlotKind(lead) : null;
    if (slot === 'name') return null;
    return done(qualifiedOptions(slot === 'function' ? index.table : index.expr, parentsBefore(q[0]), index.overloads));
  }
  if (/\.\s*$/.test(before) || (!word.text && !ctx.explicit)) return null;
  if (ADJACENT[flavor].test(before)) return null;
  if (flavor === 'sql') {
    const slot = tableSlotKind(before);
    if (slot === 'name') return null;
    if (slot === 'function') return done(index.tableOptions);
  }
  if (!exprSlot(before, flavor)) return null;
  // DAX: a table function fits anywhere an expression does.
  return done(flavor === 'dax' ? [...index.exprOptions, ...index.tableOptions] : index.exprOptions);
}

// -- Redis, etcd -----------------------------------------------------------------------------------
const COMMAND_VALID = /^[^\s"'#]*(?: [^\s"'#]*)?$/;

function commandCompletion(ctx: CompletionContext, index: FunctionIndex): CompletionResult | null {
  if (!index.commandOptions.length) return null;
  const line = ctx.state.doc.lineAt(ctx.pos);
  const before = ctx.state.sliceDoc(line.from, ctx.pos);
  const first = /^(\s*)([^\s"'#]*)$/.exec(before);
  if (first) {
    if (!first[2] && !ctx.explicit) return null;
    return { from: line.from + first[1].length, options: index.commandOptions, validFor: COMMAND_VALID };
  }
  // A container's subcommand: `CLIENT K` → `CLIENT KILL`.
  const second = /^(\s*)([^\s"'#]+) ([^\s"'#]*)$/.exec(before);
  if (!second) return null;
  const head = `${second[2].toLowerCase()} `;
  const subs = index.commandOptions.filter((o) => o.label.toLowerCase().startsWith(head));
  return subs.length ? { from: line.from + second[1].length, options: subs, validFor: COMMAND_VALID } : null;
}

// -- a JSON console's SQL lines ------------------------------------------------------------------
// The console of Elasticsearch, OpenSearch and Solr (the drivers' console.rs
// `scan`): a request is a `METHOD /path` line and its body, which goes on
// across blank lines while its braces are open; a line whose first word is
// SELECT, SHOW, DESCRIBE or DESC (any case, then a blank or the line's end)
// starts a SQL statement, which ends at a blank line, a line ending in `;`
// or the next request line; whole lines starting with `#` or `//` are
// comments, left out of everything.
const CONSOLE_METHODS = new Set(['GET', 'POST', 'PUT', 'DELETE', 'HEAD', 'PATCH']);
const CONSOLE_SQL = new Set(['SELECT', 'SHOW', 'DESCRIBE', 'DESC']);

/** A line's first word, upper case, when a blank or the line's end follows it. */
const firstWord = (line: string) => /^\s*([A-Za-z]+)(?=\s|$)/.exec(line)?.[1].toUpperCase() ?? '';
const consoleComment = (line: string) => /^\s*(?:#|\/\/)/.test(line);

/** Where the SQL statement the cursor's `line` is part of starts, from the
 *  start of `before` (the lines before it, each with its `\n`), or null when
 *  the line isn't SQL: a request, its body, a comment, or anything else. A
 *  blank line where the cursor is goes on with the statement above (what's
 *  typed there will). */
export function consoleSqlFrom(before: string, line: string): number | null {
  let cur: 'none' | 'request' | 'sql' | 'bad' = 'none';
  let from = 0;
  // The request body's open `{`/`[`, outside its strings, as the lines go.
  let depth = 0;
  let lines = 0;
  let inString = false;
  let escaped = false;
  const feed = (text: string) => {
    for (const c of text) {
      if (inString) {
        if (escaped) escaped = false;
        else if (c === '\\') escaped = true;
        else if (c === '"') inString = false;
      } else if (c === '"') inString = true;
      else if (c === '{' || c === '[') depth++;
      else if (c === '}' || c === ']') depth--;
    }
  };
  const body = (l: string) => { feed(lines++ ? `\n${l}` : l); };
  const indent = (l: string) => l.length - l.trimStart().length;
  let at = 0;
  for (const raw of before.split('\n').slice(0, -1)) {
    const start = at;
    at += raw.length + 1;
    const l = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    if (consoleComment(l)) continue;
    const word = firstWord(l);
    const method = CONSOLE_METHODS.has(word);
    if (cur === 'request' && depth > 0 && !method) { body(l); continue; }
    if (!l.trim()) { cur = 'none'; continue; }
    if (method) {
      cur = l.trim().length > word.length ? 'request' : 'bad';
      depth = lines = 0;
      inString = escaped = false;
      continue;
    }
    if (CONSOLE_SQL.has(word) && cur !== 'sql') { cur = 'sql'; from = start + indent(l); }
    if (cur === 'request') body(l);
    else if (cur === 'sql') { if (l.trimEnd().endsWith(';')) cur = 'none'; }
    else if (cur === 'none') cur = 'bad';
  }
  const l = line.endsWith('\r') ? line.slice(0, -1) : line;
  const word = firstWord(l);
  if (consoleComment(l) || CONSOLE_METHODS.has(word) || (cur === 'request' && depth > 0)) return null;
  if (cur === 'sql') return from;
  return CONSOLE_SQL.has(word) ? at + indent(l) : null;
}

/** consoleSqlFrom at the cursor, as a document position. The lines read
 *  start at most LOOK_BACK before the cursor's line. */
function consoleSqlAt(ctx: CompletionContext): number | null {
  const { doc } = ctx.state;
  const line = doc.lineAt(ctx.pos);
  let first = doc.lineAt(Math.max(0, line.from - LOOK_BACK));
  if (first.from < line.from - LOOK_BACK) first = doc.line(first.number + 1);
  const from = consoleSqlFrom(doc.sliceString(first.from, line.from), line.text);
  return from === null ? null : first.from + from;
}

/** The SQL rules on a console's SQL statement starting at `from`. */
function consoleSqlCompletion(ctx: CompletionContext, index: FunctionIndex, from: number): CompletionResult | null {
  if (!codeOffers(index)) return null;
  const word = ctx.matchBefore(WORD.sql) ?? { from: ctx.pos, text: '' };
  if (word.from < from || /^\d/.test(word.text) || idle(ctx, word.from, word.text)) return null;
  // The console leaves its comment lines out of the statement.
  const text = ctx.state.sliceDoc(from, word.from).split('\n').map((l) => (consoleComment(l) ? blank(l) : l)).join('\n');
  const scan = scanCode(text, LEX.sql);
  if (scan.inside !== 'code') return null;
  return codeAt(ctx, index, 'sql', word, scan.masked.slice(statementAt(scan.masked, scan.masked.length).from));
}

// -- JSON ------------------------------------------------------------------------------------------
const OPERATOR_VALID = /^\$[\w$.]*$/;

/** `rest` (after the cursor, to the line's end) closes the string being
 *  typed before a `:`. */
const CLOSES_KEY: Record<string, RegExp> = { '"': /^(?:[^"\\]|\\.)*"\s*:/, "'": /^(?:[^'\\]|\\.)*'\s*:/ };

/** A key goes after `before` (masked): it follows `{`, or a comma inside an
 *  object. */
function keySlot(before: string): boolean {
  const trimmed = before.trimEnd();
  const last = trimmed[trimmed.length - 1];
  return last === '{' || (last === ',' && openBracket(trimmed)?.ch === '{');
}

/** The string opened at `start` (in `masked`) with `quote` is an object's
 *  key: it's where a key goes, or `rest` closes it before a `:`. */
function jsonKeyAt(masked: string, start: number, rest: string, quote: string): boolean {
  return !!CLOSES_KEY[quote]?.test(rest) || keySlot(masked.slice(0, start));
}

function jsonCompletion(ctx: CompletionContext, index: FunctionIndex): CompletionResult | null {
  // The cheap checks first: a number, or nothing typed where nothing was asked for.
  const typed = ctx.matchBefore(/[\w$]*$/) ?? { from: ctx.pos, text: '' };
  if (/^\d/.test(typed.text) || idle(ctx, typed.from, typed.text)) return null;
  // A console's SQL line: SQL only (a catalog without SQL entries has none).
  if (index.sql) {
    const sqlFrom = consoleSqlAt(ctx);
    if (sqlFrom !== null) return consoleSqlCompletion(ctx, index.sql, sqlFrom);
  }
  if (!jsonOffers(index)) return null;
  const from = readFrom(ctx, ctx.pos, JSON_TOKENS);
  const text = ctx.state.sliceDoc(from, ctx.pos);
  const scan = scanCode(text, LEX.json);
  if (scan.inside === 'comment') return null;
  const rest = () => ctx.state.sliceDoc(ctx.pos, ctx.state.doc.lineAt(ctx.pos).to);
  if (scan.inside === 'string') {
    if (scan.quote === '/') return null;
    const start = from + scan.stringStart + 1;
    const content = text.slice(scan.stringStart + 1);
    // `"$ma|"`: an operator, at a key only (a `$` value is a field path or a variable).
    if (content.startsWith('$')) {
      return OPERATOR_VALID.test(content) && index.operatorOptions.length && jsonKeyAt(scan.masked, scan.stringStart, rest(), scan.quote)
        ? { from: start, options: index.operatorOptions, validFor: OPERATOR_VALID }
        : null;
    }
    // A string value of a catalog without operators: function queries.
    if (scan.quote === "'" || !index.exprOptions.length || index.operatorOptions.length) return null;
    if (jsonKeyAt(scan.masked, scan.stringStart, rest(), scan.quote)) return null;
    const word = ctx.matchBefore(/\w*$/);
    const wordFrom = Math.max(word?.from ?? ctx.pos, start);
    const typedHere = ctx.state.sliceDoc(wordFrom, ctx.pos);
    if ((!typedHere && !ctx.explicit) || /^\d/.test(typedHere) || ctx.state.sliceDoc(wordFrom - 1, wordFrom) === '.') return null;
    return { from: wordFrom, options: index.exprOptions, validFor: /^\w*$/, getMatch: matchShown };
  }
  // A bare `$word`: an unquoted key (the MongoDB shell's relaxed JSON).
  const op = ctx.matchBefore(/\$[\w$.]*$/);
  if (op && !/[\w$.]/.test(ctx.state.sliceDoc(op.from - 1, op.from))) {
    const key = /^[\w$.]*\s*:/.test(rest()) || keySlot(scan.masked.slice(0, op.from - from));
    return key && index.operatorOptions.length ? { from: op.from, options: index.operatorOptions, validFor: OPERATOR_VALID } : null;
  }
  // After a dot that follows a name, `)` or `]`: a method (`db.orders.fi|`,
  // `).so|`); never after a number's decimal point (`1.`).
  const word = ctx.matchBefore(/\w*$/) ?? { from: ctx.pos, text: '' };
  const before = scan.masked.slice(0, word.from - from);
  if (/^\d/.test(word.text) || !index.methodOptions.length) return null;
  if (!/[\w$)\]]\s*\.\s*$/.test(before) || /(?:^|[^\w$.])\d+\s*\.\s*$/.test(before)) return null;
  const q = QUALIFIER_BEFORE.exec(before);
  const own = q ? qualifiedOptions(index.expr.filter((g) => g.entries.some((e) => e.kind === 'scalar')), parentsBefore(q[0]), index.overloads, false) : [];
  return { from: word.from, options: own.length ? own : index.methodOptions, validFor: /^\w*$/ };
}

// -- the MongoDB shell's collections ------------------------------------------------------------
/** A collection name the shell takes after `db.` as is. */
const SHELL_IDENT = /^[A-Za-z_$][\w$]*$/;

/** Right after `db.` (the shell's database, not `x.db.` or `mydb.`), outside
 *  strings and comments: the database's collections, above the shell's
 *  methods the catalog offers there. A name that is no identifier
 *  (`order-items`) goes in as `getCollection("order-items")`. With no
 *  names known, an empty list: the slot is reached, the names are missing. */
export function collectionCompletion(ctx: CompletionContext, collections: readonly string[]): CompletionResult | null {
  const word = ctx.matchBefore(/\w*$/) ?? { from: ctx.pos, text: '' };
  const from = readFrom(ctx, word.from, JSON_TOKENS);
  const scan = scanCode(ctx.state.sliceDoc(from, word.from), LEX.json);
  if (scan.inside !== 'code') return null;
  const db = /(?<![\w$])db\s*\.\s*$/.exec(scan.masked);
  if (!db || /\.\s*$/.test(scan.masked.slice(0, db.index))) return null;
  const options: Completion[] = collections.map((name) =>
    SHELL_IDENT.test(name) ? { label: name, type: 'class', boost: 1 } : { label: name, type: 'class', boost: 1, apply: `getCollection(${JSON.stringify(name)})` });
  return { from: word.from, options, validFor: /^\w*$/ };
}

// -- the graph's names in Cypher -----------------------------------------------------------------
/** What the graph knows: its labels, its relationship types, and each one's
 *  properties (undefined: not loaded yet). */
export interface GraphNames {
  labels: readonly string[];
  relationships: readonly string[];
  properties: (name: string) => readonly string[] | undefined;
}

export interface CypherNames {
  result: CompletionResult | null;
  /** A label or type whose properties the slot needs and aren't loaded. */
  needColumns?: string;
  /** The slot takes labels or types and none are known yet. */
  needNames?: boolean;
}

const CYPHER_IDENT = /^[A-Za-z_]\w*$/;
const cypherName = (name: string, type: string): Completion =>
  CYPHER_IDENT.test(name) ? { label: name, type, boost: 1 } : { label: name, type, boost: 1, apply: `\`${name.replace(/`/g, '``')}\`` };
/** A name in a pattern, bare or in backticks (masked inside: blanks). */
const C_NAME = String.raw`(?:[A-Za-z_]\w*|\`[^\`]*\`)`;
/** The colon of a label or type expression up to the cursor: `:`, `:A:`,
 *  `:A|`, `:A&!`, `:A|:`. */
const LABEL_SLOT = new RegExp(String.raw`:\s*!?\s*(?:${C_NAME}\s*[:|&]\s*:?\s*!?\s*)*$`);

/** The first label or type a pattern gives `variable` in `text` (masked;
 *  the name read from `source`, the same text unmasked). */
function boundTo(variable: string, text: string, source: string): string | null {
  const m = new RegExp(String.raw`[(\[]\s*${variable}\s*:\s*!?\s*(${C_NAME})`).exec(text);
  if (!m) return null;
  const at = m.index + m[0].length - m[1].length;
  const name = source.slice(at, at + m[1].length);
  return name.startsWith('`') ? name.slice(1, -1).replace(/``/g, '`') : name;
}

/** Cypher's names where a query takes one: labels after a node pattern's
 *  colon (`(n:`, `:A|`, and a predicate's `WHERE n:`), relationship types
 *  after a relationship pattern's (`-[r:`), and the properties of the label
 *  or type a variable is bound to after `n.` and in a pattern's map
 *  (`(n:Person {`). Null where none goes (a string, a comment, a map's
 *  value, an unbound variable: functions may go there). */
export function cypherNameCompletion(ctx: CompletionContext, graph: GraphNames): CypherNames {
  const none: CypherNames = { result: null };
  const word = ctx.matchBefore(/\w*$/) ?? { from: ctx.pos, text: '' };
  const from = readFrom(ctx, word.from);
  const source = ctx.state.sliceDoc(from, word.from);
  const scan = scanCode(source, LEX.cypher);
  if (scan.inside !== 'code') return none;
  // The statement the cursor is in.
  const start = scan.masked.lastIndexOf(';') + 1;
  const text = scan.masked.slice(start);
  const raw = source.slice(start);
  const result = (options: Completion[]): CompletionResult => ({ from: word.from, options, validFor: /^\w*$/ });
  const properties = (name: string): CypherNames => {
    const props = graph.properties(name);
    return props ? { result: result(props.map((p) => ({ label: p, type: 'property', boost: 1 }))) } : { result: result([]), needColumns: name };
  };
  const open = openBracket(text);

  // A label or a relationship type.
  if (LABEL_SLOT.test(text)) {
    const colon = text.length - (LABEL_SLOT.exec(text)?.[0].length ?? 0);
    if (open?.ch === '{') {
      // A map's key (`{name:`) is no label: its value follows.
      const inMap = text.slice(open.at + 1, colon);
      if (/^\s*(?:[^,]*,)*\s*\w+\s*$/.test(inMap) && !/[()[\]]/.test(inMap)) return none;
    }
    // `-` before `[` makes a relationship pattern; a `[` alone is a list.
    const relationship = open?.ch === '[' && /[-<]\s*$/.test(text.slice(0, open.at));
    const names = relationship ? graph.relationships : graph.labels;
    if (!names.length) return { result: result([]), needNames: true };
    return { result: result(names.map((n) => cypherName(n, relationship ? 'type' : 'class'))) };
  }

  // A property after a bound variable's dot.
  const dot = /(?<![\w.$`])([A-Za-z_]\w*)\s*\.\s*$/.exec(text);
  if (dot) {
    const name = boundTo(dot[1], text, raw);
    return name ? properties(name) : none;
  }

  // A key in a pattern's map: `(n:Person {`, `{name: 'x', `.
  if (open?.ch === '{' && /^(?:[^,:]*:[^,]*,)*\s*$/.test(text.slice(open.at + 1))) {
    const m = new RegExp(String.raw`[(\[]\s*(?:[A-Za-z_]\w*)?\s*:\s*!?\s*(${C_NAME})(?:\s*[:|&]\s*!?\s*${C_NAME})*\s*$`).exec(text.slice(0, open.at));
    if (m) {
      const at = m.index + m[0].length - m[0].slice(m[0].indexOf(m[1], m[0].indexOf(':'))).length;
      const label = raw.slice(at, at + m[1].length);
      return properties(label.startsWith('`') ? label.slice(1, -1).replace(/``/g, '`') : label);
    }
  }
  return none;
}

// -- InfluxDB's names in Flux ---------------------------------------------------------------------
/** What InfluxDB knows: the buckets, the tab's bucket, and each bucket's
 *  measurements and each measurement's field keys (undefined: not loaded
 *  yet). */
export interface FluxNames {
  buckets: readonly string[];
  bucket: string;
  measurements: (bucket: string) => readonly string[] | undefined;
  fields: (bucket: string, measurement: string) => readonly string[] | undefined;
}

export interface FluxNameResult {
  result: CompletionResult | null;
  kind?: 'bucket' | 'measurement' | 'field';
  /** The bucket the slot's measurements and fields are of: the one the
   *  query's `from(bucket: "…")` reads, else the tab's. */
  bucket?: string;
  /** A measurement whose fields the slot needs and aren't loaded. */
  needColumns?: string;
  /** A bucket whose measurements the slot needs and aren't loaded. */
  needDatabase?: string;
  /** The slot takes buckets or measurements and none are known yet. */
  needNames?: boolean;
}

/** `r._measurement ==` or `r["_measurement"] !=`, at the end. */
const fluxCompared = (key: string) => new RegExp(String.raw`(?:\.\s*${key}|\[\s*"${key}"\s*\])\s*[!=]=\s*$`);
const FLUX_MEASUREMENT = fluxCompared('_measurement');
const FLUX_FIELD = fluxCompared('_field');

const FLUX_FROM = /\bfrom\s*\(\s*bucket\s*:\s*"((?:[^"\\\n]|\\.)*)"/g;

/** InfluxDB's names inside the Flux string that names one: the buckets in
 *  `from(bucket: "`, the measurements where `_measurement` is compared, and
 *  where `_field` is, the fields of the measurement the query compares
 *  `_measurement` to; both of the bucket the query's last `from()` before
 *  the cursor reads, else the tab's. Null anywhere else. */
export function fluxNameCompletion(ctx: CompletionContext, names: FluxNames): FluxNameResult {
  const none: FluxNameResult = { result: null };
  const line = ctx.state.doc.lineAt(ctx.pos);
  const from = Math.min(readFrom(ctx, ctx.pos), line.from);
  const source = ctx.state.sliceDoc(from, ctx.pos);
  const scan = scanCode(source, LEX.flux);
  if (scan.inside !== 'string' || scan.quote !== '"') return none;
  const typed = source.slice(scan.stringStart + 1);
  if (/[\\\n]/.test(typed)) return none;
  const before = source.slice(0, scan.stringStart);
  const masked = scan.masked.slice(0, scan.stringStart);
  const result = (list: readonly string[]): CompletionResult => ({
    from: ctx.pos - typed.length,
    options: list.map((n) => {
      const escaped = JSON.stringify(n).slice(1, -1);
      return escaped === n ? { label: n, type: 'class', boost: 1 } : { label: n, type: 'class', boost: 1, apply: escaped };
    }),
    validFor: /^[^"\\]*$/,
  });
  if (/\bbucket\s*:\s*$/.test(masked)) {
    return names.buckets.length ? { result: result(names.buckets), kind: 'bucket' } : { result: result([]), kind: 'bucket', needNames: true };
  }
  const reads = [...before.matchAll(FLUX_FROM)];
  const bucket = reads.length ? (JSON.parse(`"${reads[reads.length - 1][1]}"`) as string) : names.bucket;
  if (FLUX_MEASUREMENT.test(before)) {
    const list = names.measurements(bucket);
    if (!list) return { result: result([]), kind: 'measurement', bucket, needDatabase: bucket };
    return list.length || bucket !== names.bucket
      ? { result: result(list), kind: 'measurement', bucket }
      : { result: result([]), kind: 'measurement', bucket, needNames: true };
  }
  if (FLUX_FIELD.test(before)) {
    const compared = [...before.matchAll(/(?:\.\s*_measurement|\[\s*"_measurement"\s*\])\s*==\s*"((?:[^"\\\n]|\\.)*)"/g)];
    const last = compared[compared.length - 1];
    if (!last) return none;
    const measurement = JSON.parse(`"${last[1]}"`) as string;
    const fields = names.fields(bucket, measurement);
    return fields ? { result: result(fields), kind: 'field', bucket } : { result: result([]), kind: 'field', bucket, needColumns: measurement };
  }
  return none;
}

// -- the source -----------------------------------------------------------------------------------
/** The catalog's entries that fit where the cursor is, or null. `dialect`:
 *  the editor's, for how SQL comments nest (sqlLexer.ts). */
export function functionCompletion(ctx: CompletionContext, index: FunctionIndex, flavor: FunctionFlavor, dialect = ''): CompletionResult | null {
  if (!offersAny(index, flavor)) return null;
  switch (flavor) {
    case 'commands': return commandCompletion(ctx, index);
    case 'json': return jsonCompletion(ctx, index);
    default: return codeCompletion(ctx, index, flavor, dialect);
  }
}

/** The keywords without those the functions offered here name (`LEFT`,
 *  `REPLACE` in MySQL): the function stands for them. */
export function withoutFunctionNames(keywords: CompletionResult, functions: CompletionResult | null): CompletionResult {
  // Only the names written bare: `sales.left` doesn't stand for LEFT.
  const names = new Set((functions?.options ?? []).filter((o) => !o.displayLabel).map((o) => o.label.toLowerCase()));
  if (!names.size) return keywords;
  const options = keywords.options.filter((o) => !names.has(o.label.toLowerCase()));
  return options.length === keywords.options.length ? keywords : { ...keywords, options };
}

// -- procedures after EXEC and CALL ------------------------------------------------------------------
/** How a procedure is called: T-SQL's `EXEC p @a = 1`, or `CALL p(1)`. */
export type ExecStyle = 'tsql' | 'call';

/** How a procedure is written after `keyword` in `dialect`; null where
 *  that keyword doesn't run one there.
 *  - CALL: `CALL p(…)` everywhere.
 *  - EXECUTE PROCEDURE: Firebird's and Informix's `p(…)`; on PostgreSQL it
 *    names a trigger's function, not a procedure.
 *  - EXEC and EXECUTE: T-SQL's named arguments on SQL Server's and SAP
 *    ASE's dialects, and on `standard` (SQL Server behind the generic ODBC
 *    preset); `EXEC p(…)` on Oracle (SQL*Plus). Elsewhere EXECUTE runs a
 *    prepared statement (PostgreSQL, MySQL, Db2) or dynamic SQL
 *    (Snowflake's EXECUTE IMMEDIATE), and procedures go by CALL. */
export function execStyle(keyword: string, dialect: string): ExecStyle | null {
  if (keyword === 'call') return 'call';
  if (keyword === 'execute procedure') return dialect === 'postgres' ? null : 'call';
  if (dialect === 'mssql' || dialect === 'sybase' || dialect === 'standard') return 'tsql';
  return dialect === 'oracle' ? 'call' : null;
}

/** The keyword a procedure's name goes after, at the end of `before`, in
 *  lower case with single blanks (`exec`, `execute`, `execute procedure`,
 *  `call`); null when there is none. */
export function procedureKeyword(before: string): string | null {
  const m = /\b(exec|execute(?:\s+procedure)?|call)\s+$/i.exec(before);
  return m ? m[1].toLowerCase().replace(/\s+/g, ' ') : null;
}

/** A procedure's name goes after `before`: EXEC, EXECUTE, EXECUTE
 *  PROCEDURE or CALL. */
export function procedureSlot(before: string): boolean {
  return procedureKeyword(before) !== null;
}

/** What picking a procedure inserts, as a snippet: T-SQL's
 *  `name @a = ${}, @b = ${} OUTPUT` (OUTPUT for the parameters that give a
 *  value back), else `name(${a}, ${b})`; null when its parameters aren't
 *  known. */
export function procedureSnippet(name: string, params: readonly ParamInfo[] | null, style: ExecStyle): string | null {
  if (!params) return null;
  if (style === 'tsql') {
    // A parameter without a name goes by position.
    const args = params.map((p) => `${p.name ? `${snippetLiteral(p.name)} = ` : ''}${snippetField('')}${p.mode === 'out' || p.mode === 'in_out' ? ' OUTPUT' : ''}`);
    return args.length ? `${snippetLiteral(name)} ${args.join(', ')}` : snippetLiteral(name);
  }
  return `${snippetLiteral(name)}(${params.map((p) => snippetField(p.name.replace(/^[@:]/, ''))).join(', ')})`;
}

/** The procedures after EXEC or CALL (bare, or after their schema's dot),
 *  shown whole and inserted with their parameters (`paramsFor`: the
 *  routine's own, else the catalog's `args` read as parameters, else null:
 *  then just the name, with `()` for CALL). */
export function procedureCompletion(
  ctx: CompletionContext,
  index: FunctionIndex,
  dialect: string,
  paramsFor: (f: FunctionInfo) => readonly ParamInfo[] | null,
): CompletionResult | null {
  if (!index.procs.length) return null;
  const word = ctx.matchBefore(WORD.sql) ?? { from: ctx.pos, text: '' };
  const head = ctx.state.sliceDoc(Math.max(0, word.from - 300), word.from);
  const q = QUALIFIER_BEFORE.exec(head);
  const keyword = procedureKeyword(q ? head.slice(0, q.index) : head);
  if (keyword === null) return null;
  if (!q && !word.text && !ctx.explicit) return null;
  if (inStringOrComment(ctx)) return null;
  const style = execStyle(keyword, dialect);
  if (!style) return null;
  const apply = (text: string, g: Group) => (view: EditorView, completion: Completion, from: number, to: number) => {
    const template = procedureSnippet(text, paramsFor(g.entries[0]), style);
    if (template !== null) snippet(template)(view, completion, from, to);
    else (style === 'tsql' ? commandApply(text) : callApply(text))(view, completion, from, to);
  };
  const make = (g: Group, label: string, whole: string): Completion => ({
    ...option(g, label, index.overloads, () => apply(whole, g), 'function', FUNCTION_BOOST),
    ...(whole !== label ? { displayLabel: whole } : {}),
  });
  let options: Completion[];
  if (q) {
    const typed = parentsBefore(q[0]).map((p) => p.toLowerCase());
    options = index.procs
      .filter((g) => g.qualifier.length && g.qualifier.length <= typed.length
        && g.qualifier.every((p, i) => p.toLowerCase() === typed[typed.length - g.qualifier.length + i]))
      .map((g) => make(g, g.name, g.name));
  } else {
    options = index.procs.map((g) => make(g, g.name, [...g.qualifier, g.name].join('.')));
  }
  return options.length ? { from: word.from, options, validFor: VALID.sql, getMatch: matchShown } : null;
}
