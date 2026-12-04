// Signature help in the SQL editor: inside a call's parentheses (or after
// `EXEC proc` in T-SQL) a tooltip shows the function's parameters with the
// one being typed highlighted. The parameters come from the routine's own
// signature (`routine_parameters`, routineParams.ts) when the engine gives
// it, else from the catalog's `args` when it reads as `name type, …`;
// otherwise the tooltip shows `args` whole.
import type { FunctionInfo, ParamMode, RoutineSignature } from '../api/types';
import { PATH_SOURCE, splitPath, statementAt } from './sqlCompletion';

export interface ParamInfo {
  name: string;
  /** '' when the engine gives names only. */
  type: string;
  mode: ParamMode;
  /** It has a default: the call may leave it out. */
  optional: boolean;
}

/** `text` cut at its commas outside parentheses, brackets, `<…>` and
 *  quotes. */
function splitTop(text: string): string[] {
  const out: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "'" || c === '"' || c === '`') {
      const j = text.indexOf(c, i + 1);
      i = j < 0 ? text.length : j;
    } else if (c === '(' || c === '[' || c === '<') depth++;
    else if (c === ')' || c === ']' || c === '>') depth = Math.max(0, depth - 1);
    else if (c === ',' && !depth) {
      out.push(text.slice(start, i));
      start = i + 1;
    }
  }
  out.push(text.slice(start));
  return out;
}

const MODE_BEFORE = /^(in\s+out|inout|in|out|variadic)\s+/i;
/** Oracle writes the mode after the name: `a IN OUT NUMBER`. */
const MODE_AFTER = /^(in\s+out|inout|in|out)\s+(?=\S)/i;
const PARAM_NAME = /^(?:[@:]?[\p{L}_][\p{L}\p{N}_$#]*|"[^"]+"|`[^`]+`|\[[^\]]+\])/u;

function modeOf(word: string): ParamMode {
  const w = word.toLowerCase().replace(/\s+/g, ' ');
  if (w === 'out') return 'out';
  if (w === 'inout' || w === 'in out') return 'in_out';
  if (w === 'variadic') return 'variadic';
  return 'in';
}

function parseParam(raw: string): ParamInfo | null {
  let item = raw.trim();
  let mode: ParamMode = 'in';
  const before = MODE_BEFORE.exec(item);
  if (before) {
    mode = modeOf(before[1]);
    item = item.slice(before[0].length);
  }
  const name = PARAM_NAME.exec(item);
  if (!name) return null;
  let rest = item.slice(name[0].length);
  if (!/^\s/.test(rest)) return null;
  rest = rest.trim();
  const after = before ? null : MODE_AFTER.exec(rest);
  if (after) {
    mode = modeOf(after[1]);
    rest = rest.slice(after[0].length);
  }
  // T-SQL: `@x int = 1 OUTPUT`, `@t dbo.Lista READONLY`.
  const output = /\s+output$/i.exec(rest);
  if (output) {
    mode = 'in_out';
    rest = rest.slice(0, output.index);
  }
  rest = rest.replace(/\s+readonly$/i, '');
  let optional = false;
  const def = /\s+default\b|\s*:?=(?!>)/i.exec(rest);
  if (def) {
    optional = true;
    rest = rest.slice(0, def.index);
  }
  const type = rest.trim();
  // A bracket other than an array's `[]` is the catalog's optional-argument notation.
  if (!type || type.includes('...') || /[[\]]/.test(type.replace(/\[\d*\]/g, ''))) return null;
  return { name: name[0], type, mode, optional };
}

/** The catalog's `args` as parameters, when every one of them reads as
 *  `[IN|OUT|INOUT|IN OUT|VARIADIC] name type [DEFAULT …|= …] [OUTPUT]`;
 *  null when they don't (types only, `[, optional]` notation, `...`). */
export function parseArgs(args: string): ParamInfo[] | null {
  const t = args.trim();
  if (!t.startsWith('(') || !t.endsWith(')')) return null;
  const inner = t.slice(1, -1);
  if (!inner.trim()) return [];
  const out: ParamInfo[] = [];
  for (const raw of splitTop(inner)) {
    const p = parseParam(raw);
    if (!p) return null;
    out.push(p);
  }
  return out;
}

/** A routine signature's parameters. */
export function paramsOf(sig: RoutineSignature): ParamInfo[] {
  return sig.params.map((p) => ({ name: p.name, type: p.data_type, mode: p.mode, optional: p.has_default }));
}

/** The call the caret is in. */
export interface CallSite {
  /** The function as written (`['sales', 'total']`). */
  path: string[];
  /** Where its `(` is, or where the arguments of `EXEC proc` start. */
  open: number;
  /** The argument being typed, from 0. */
  arg: number;
  /** The parameter it names (T-SQL `@a = `, `a => `), without its `@`. */
  named: string | null;
  style: 'paren' | 'exec';
}

/** Words before a `(` that make no call: list heads and keywords. */
const NOT_CALL = new Set(
  'values in exists any all some over as using on from join select where and or not then else when case by set into is like between having return returns with lateral apply table key unique primary foreign check constraint index window partition filter within group order union except intersect limit offset fetch default'.split(' '),
);
/** A `(` after these opens a list of names being defined, not a call. */
const DEFINES = /(?:\b(?:into|table|view|index|function|trigger|references|type|key|unique)|(?<!\bexecute\s+)\bprocedure)\s*$/i;
const PATH_END = new RegExp(String.raw`(${PATH_SOURCE})\s*$`);
/** `EXEC proc`, `EXECUTE @rc = proc`, `EXECUTE PROCEDURE proc` at a line's start. */
const EXEC_HEAD = new RegExp(String.raw`(?:^|\n)[ \t]*exec(?:ute)?\s+(?:procedure\s+)?(?:@[\w$#]+\s*=\s*)?(${PATH_SOURCE})(?=\s)`, 'gi');
/** A line starting with one of these starts another statement (T-SQL
 *  needs no `;`). */
const NEXT_STATEMENT = /\n[ \t]*(?:select|insert|update|delete|merge|exec|execute|if|while|begin|end|declare|set|print|with|create|alter|drop|return|truncate|use|go|raiserror|throw)\b/i;

/** Which argument the end of `args` (the text after the `(` or the
 *  procedure's name) is in, and the parameter it names. */
function argumentAt(args: string): { arg: number; named: string | null } {
  let depth = 0;
  let arg = 0;
  let start = 0;
  for (let i = 0; i < args.length; i++) {
    const c = args[i];
    if (c === '"' || c === '`') {
      const j = args.indexOf(c, i + 1);
      i = j < 0 ? args.length : j;
    } else if (c === '(' || c === '[') depth++;
    else if (c === ')' || c === ']') depth = Math.max(0, depth - 1);
    else if (c === ',' && !depth) {
      arg++;
      start = i + 1;
    }
  }
  const current = args.slice(start);
  const named = /^\s*@([\w$#]+)\s*=(?!=)/.exec(current) ?? /^\s*([\w$#]+)\s*=>/.exec(current);
  return { arg, named: named ? named[1] : null };
}

/** The call around `pos` in `masked` (maskSql): the innermost `(` still
 *  open in the statement that a function's name precedes (a grouping `(`
 *  is looked through; a subquery, a list such as `IN (` or `VALUES (`, or
 *  the names of `CREATE FUNCTION f(` and `INSERT INTO t (` end the search),
 *  else `EXEC proc ` at a line's start. Null when there is none. */
export function callAt(masked: string, pos: number): CallSite | null {
  const stmt = statementAt(masked, pos);
  const text = masked.slice(stmt.from, pos);
  const open: number[] = [];
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"' || c === '`') {
      const j = text.indexOf(c, i + 1);
      if (j < 0) return null;
      i = j;
    } else if (c === '(') open.push(i);
    else if (c === ')') open.pop();
  }
  for (let k = open.length - 1; k >= 0; k--) {
    const at = open[k];
    const head = text.slice(Math.max(0, at - 300), at);
    const m = PATH_END.exec(head);
    if (!m || /^\d/.test(m[1])) {
      if (/^\s*(?:select|with|values)\b/i.test(text.slice(at + 1))) return null;
      continue;
    }
    const path = splitPath(m[1]);
    if (path.length === 1 && NOT_CALL.has(path[0].toLowerCase())) return null;
    if (DEFINES.test(head.slice(0, m.index))) return null;
    return { path, open: stmt.from + at, ...argumentAt(text.slice(at + 1)), style: 'paren' };
  }
  let exec: RegExpExecArray | null = null;
  const re = new RegExp(EXEC_HEAD);
  for (let m = re.exec(text); m; m = re.exec(text)) exec = m;
  if (!exec) return null;
  const end = exec.index + exec[0].length;
  const args = text.slice(end);
  if (NEXT_STATEMENT.test(args)) return null;
  return { path: splitPath(exec[1]), open: stmt.from + end, ...argumentAt(args), style: 'exec' };
}

const byNameMemo = new WeakMap<readonly FunctionInfo[], Map<string, FunctionInfo[]>>();

/** The catalog entries a call's path names: by name (any case); a
 *  qualified path, those of that schema or package (built-ins when none
 *  is). */
export function entriesFor(list: readonly FunctionInfo[], path: readonly string[]): FunctionInfo[] {
  let byName = byNameMemo.get(list);
  if (!byName) {
    byName = new Map();
    for (const f of list) {
      const k = f.name.toLowerCase();
      const group = byName.get(k);
      if (group) group.push(f);
      else byName.set(k, [f]);
    }
    byNameMemo.set(list, byName);
  }
  if (!path.length) return [];
  const all = byName.get(path[path.length - 1].toLowerCase()) ?? [];
  if (path.length === 1) return all;
  // A dotted name (`apoc.coll.sum`, `PKG.PROC`) is one entry.
  const whole = byName.get(path.join('.').toLowerCase());
  if (whole) return whole;
  const qualifier = path.slice(0, -1).map((p) => p.toLowerCase());
  const own = all.filter((f) => {
    const s = f.schema.toLowerCase();
    return !!s && (s === qualifier[qualifier.length - 1] || s === qualifier.join('.'));
  });
  return own.length ? own : all.filter((f) => !f.schema);
}

/** One way to call it: its parameters when known, else the catalog's text. */
export interface Candidate {
  params: ParamInfo[] | null;
  args: string;
  returns: string;
}

export interface SignatureView {
  text: string;
  /** The current parameter's part of `text` ([from, to)), or null. */
  active: [number, number] | null;
}

const MODE_TEXT: Record<ParamMode, string> = { in: '', out: 'OUT ', in_out: 'INOUT ', variadic: 'VARIADIC ' };
const bareName = (n: string) => n.replace(/^[@:]/, '').toLowerCase();

/** The parameter `site` is at: the named one, else by position (the last
 *  one when it is variadic); -1 when none. */
function activeParam(params: readonly ParamInfo[], site: Pick<CallSite, 'arg' | 'named'>): number {
  if (site.named) return params.findIndex((p) => bareName(p.name) === site.named!.toLowerCase());
  if (site.arg < params.length) return site.arg;
  return params[params.length - 1]?.mode === 'variadic' ? params.length - 1 : -1;
}

/** The tooltip's text: `name(p1, p2) → returns`, each parameter as
 *  `[MODE ]name type`, optional ones in `[ ]`, then `more(n)` when other
 *  overloads exist. The candidate shown is the first whose parameters
 *  reach the current argument, else the first with parameters, else the
 *  first (its `args` whole, nothing highlighted). */
export function signatureView(name: string, candidates: readonly Candidate[], site: Pick<CallSite, 'arg' | 'named'>, more: (n: number) => string): SignatureView {
  if (!candidates.length) return { text: name, active: null };
  const chosen = candidates.find((c) => c.params && activeParam(c.params, site) >= 0) ?? candidates.find((c) => c.params) ?? candidates[0];
  const tail = candidates.length > 1 ? `  ${more(candidates.length - 1)}` : '';
  const returns = chosen.returns ? ` → ${chosen.returns}` : '';
  if (!chosen.params) return { text: `${name}${chosen.args}${returns}${tail}`, active: null };
  const current = activeParam(chosen.params, site);
  let text = `${name}(`;
  let active: [number, number] | null = null;
  chosen.params.forEach((p, i) => {
    if (i) text += ', ';
    const body = `${MODE_TEXT[p.mode]}${p.name}${p.type ? ` ${p.type}` : ''}`;
    if (p.optional) text += '[';
    if (i === current) active = [text.length, text.length + body.length];
    text += body;
    if (p.optional) text += ']';
  });
  return { text: `${text})${returns}${tail}`, active };
}
