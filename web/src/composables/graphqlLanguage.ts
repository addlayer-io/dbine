import { StreamLanguage, StringStream, type StreamParser } from '@codemirror/language';
import type { Completion, CompletionContext, CompletionResult } from '@codemirror/autocomplete';
import type { FunctionInfo } from '../api/types';

// GraphQL in the query editor (the Weaviate driver says `language:
// "graphql"`): a tokenizer for highlighting and the completion of the
// connection's collections and properties and of Weaviate's GraphQL
// arguments, operators and fields. The console mixes two kinds of unit, as
// the driver splits them (crates/drivers/weaviate/src/console.rs):
// - a GraphQL query, from a line starting with `{` or `query` to where its
//   braces close (blank lines inside it are its own);
// - a REST request: a line `METHOD /path`, then an optional JSON body on the
//   lines below, up to a blank line.
// The tokenizer follows both: GraphQL's `#` comments, strings and block
// strings ("""…"""), `$variables` and `@directives`; the request line's
// method and path; the body's JSON keys and values.
//
// Completion reads the GraphQL around the cursor as nested frames (selection
// sets, argument lists, input objects, lists) to know what goes there:
// `Get`/`Aggregate`/`Explore` at the top, the collections inside them, a
// collection's arguments in its parentheses and its properties (plus
// `_additional`, or `meta` and `groupedBy` in an Aggregate) in its braces,
// each search argument's keys (`where`'s path, operator and value keys), the
// operators after `operator:`, and the property names inside `path: ["…"]`.
// What a list offers is filtered by the function catalog when it's loaded
// (crates/drivers/weaviate/src/functions: by the server's version and
// modules), so `nearText` shows only with a vectorizer.

export const REST_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD'];
const REQUEST_LINE = /^\s*(?:GET|POST|PUT|PATCH|DELETE|HEAD)\s+\//i;

/** GraphQL's own words. */
const KEYWORDS = new Set(['query', 'mutation', 'subscription', 'fragment', 'on']);
/** Weaviate's operations, under the query's root. */
export const OPERATIONS = ['Get', 'Aggregate', 'Explore'];
/** `where`'s operators. */
export const OPERATORS = [
  'Equal', 'NotEqual', 'GreaterThan', 'GreaterThanEqual', 'LessThan', 'LessThanEqual', 'Like', 'WithinGeoRange', 'IsNull',
  'ContainsAny', 'ContainsAll', 'ContainsNone', 'And', 'Or', 'Not',
];
const ENUMS = new Set([...OPERATORS, 'asc', 'desc', 'rankedFusion', 'relativeScoreFusion', 'ONE', 'QUORUM', 'ALL']);
/** A collection's arguments in Get and Aggregate. */
export const ARGUMENTS = [
  'where', 'limit', 'offset', 'after', 'sort', 'tenant', 'nearVector', 'nearObject', 'nearText', 'nearImage', 'nearAudio', 'nearVideo',
  'nearThermal', 'nearDepth', 'nearIMU', 'hybrid', 'bm25', 'ask', 'groupBy', 'group', 'autocut', 'consistencyLevel', 'objectLimit',
];
/** The keys of each argument's input object. */
const INPUT_KEYS: Record<string, string[]> = {
  where: ['path', 'operator', 'operands', 'valueText', 'valueInt', 'valueNumber', 'valueBoolean', 'valueDate', 'valueGeoRange', 'valueString'],
  nearVector: ['vector', 'certainty', 'distance', 'targetVectors', 'targets', 'vectorPerTarget'],
  nearObject: ['id', 'beacon', 'certainty', 'distance', 'targetVectors', 'targets'],
  nearText: ['concepts', 'certainty', 'distance', 'moveTo', 'moveAwayFrom', 'targetVectors', 'targets'],
  moveTo: ['concepts', 'objects', 'force'],
  moveAwayFrom: ['concepts', 'objects', 'force'],
  nearImage: ['image', 'certainty', 'distance', 'targetVectors'],
  hybrid: ['query', 'alpha', 'properties', 'fusionType', 'vector', 'targetVectors', 'maxVectorDistance', 'bm25SearchOperator', 'searches'],
  bm25: ['query', 'properties', 'searchOperator'],
  searchOperator: ['operator', 'minimumOrTokensMatch'],
  bm25SearchOperator: ['operator', 'minimumOrTokensMatch'],
  sort: ['path', 'order'],
  groupBy: ['path', 'groups', 'objectsPerGroup'],
  group: ['type', 'force'],
  ask: ['question', 'properties', 'certainty', 'rerank'],
  valueGeoRange: ['geoCoordinates', 'distance'],
  geoCoordinates: ['latitude', 'longitude'],
  distance: ['max'],
  targets: ['targetVectors', 'combination', 'weights'],
};
INPUT_KEYS.operands = INPUT_KEYS.where;
/** What a key's value is chosen from. */
const VALUES: Record<string, string[]> = {
  operator: OPERATORS,
  order: ['asc', 'desc'],
  fusionType: ['rankedFusion', 'relativeScoreFusion'],
  consistencyLevel: ['ONE', 'QUORUM', 'ALL'],
};
/** `_additional`'s fields. */
export const ADDITIONAL = [
  'id', 'vector', 'vectors', 'distance', 'certainty', 'score', 'explainScore', 'creationTimeUnix', 'lastUpdateTimeUnix', 'isConsistent',
  'queryProfile', 'generate', 'rerank', 'answer', 'group', 'summary',
];
/** What an Aggregate gives of a property. */
export const FIGURES = [
  'count', 'type', 'mean', 'median', 'mode', 'maximum', 'minimum', 'sum', 'topOccurrences', 'totalTrue', 'totalFalse', 'percentageTrue',
  'percentageFalse', 'pointingTo',
];
/** The REST paths offered after a method. */
const PATHS = [
  '/v1/schema', '/v1/objects', '/v1/batch/objects', '/v1/batch/references', '/v1/graphql', '/v1/meta', '/v1/nodes?output=verbose',
  '/v1/cluster/statistics', '/v1/aliases', '/v1/backups/filesystem', '/v1/authz/roles', '/v1/users/own-info', '/v1/.well-known/ready',
];

// -- highlighting ---------------------------------------------------------------------------------

export interface GraphqlState {
  /** Between units, in a GraphQL query, or in a REST request's body. */
  mode: 'none' | 'graphql' | 'body';
  /** GraphQL's open braces, parentheses and brackets. */
  depth: number;
  /** Inside a """block string""". */
  block: boolean;
  /** The line being read is a request line (`METHOD /path`). */
  request: boolean;
}

/** A `"…"` string from its opening quote; false when the line ends first. */
function quoted(s: StringStream): boolean {
  s.next();
  let escaped = false;
  for (let c = s.next(); c !== undefined; c = s.next()) {
    if (escaped) escaped = false;
    else if (c === '\\') escaped = true;
    else if (c === '"') return true;
  }
  return false;
}

function json(s: StringStream): string | null {
  if (s.peek() === '"') {
    quoted(s);
    return s.match(/^\s*:/, false) ? 'propertyName' : 'string';
  }
  if (s.match(/^-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?/)) return 'number';
  if (s.match(/^(?:true|false)\b/)) return 'bool';
  if (s.match(/^null\b/)) return 'null';
  if (s.match(/^[{}[\]]/)) return 'bracket';
  if (s.match(/^[:,]/)) return 'punctuation';
  s.next();
  return null;
}

function graphql(s: StringStream, st: GraphqlState): string | null {
  if (s.peek() === '#') {
    s.skipToEnd();
    return 'comment';
  }
  if (s.match('"""')) {
    st.block = true;
    return blockString(s, st);
  }
  if (s.peek() === '"') {
    quoted(s);
    return 'string';
  }
  if (s.match(/^-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?/)) return 'number';
  if (s.match(/^\$[_A-Za-z]\w*/)) return 'variableName.special';
  if (s.match(/^@[_A-Za-z]\w*/)) return 'meta';
  if (s.match('...')) return 'operator';
  const name = s.match(/^[_A-Za-z]\w*/) as RegExpMatchArray | null;
  if (name) {
    const w = name[0];
    if (KEYWORDS.has(w)) return 'keyword';
    if (w === 'true' || w === 'false') return 'bool';
    if (w === 'null') return 'null';
    if (OPERATIONS.includes(w)) return 'keyword';
    if (ENUMS.has(w)) return 'atom';
    if (s.match(/^\s*:/, false)) return 'propertyName';
    if (/^[A-Z]/.test(w)) return 'typeName';
    return 'propertyName';
  }
  if (s.match(/^[{([]/)) {
    st.depth++;
    return 'bracket';
  }
  if (s.match(/^[})\]]/)) {
    st.depth = Math.max(0, st.depth - 1);
    return 'bracket';
  }
  if (s.match(/^[:,=!|&]/)) return 'punctuation';
  s.next();
  return null;
}

function blockString(s: StringStream, st: GraphqlState): string {
  while (!s.eol()) {
    if (s.match('\\"""')) continue;
    if (s.match('"""')) {
      st.block = false;
      break;
    }
    s.next();
  }
  return 'string';
}

function token(s: StringStream, st: GraphqlState): string | null {
  if (s.sol()) {
    st.request = false;
    if (!st.block && (st.mode !== 'graphql' || st.depth === 0) && REQUEST_LINE.test(s.string)) {
      st.mode = 'body';
      st.request = true;
    } else if (st.mode === 'none' && s.string.trim()) {
      st.mode = 'graphql';
      st.depth = 0;
    }
  }
  if (st.block) return blockString(s, st);
  if (s.eatSpace()) return null;
  if (st.request) {
    if (s.match(/^(?:GET|POST|PUT|PATCH|DELETE|HEAD)\b/i)) return 'keyword';
    if (s.match(/^\S+/)) return 'string.special';
    s.next();
    return null;
  }
  if (st.mode === 'body') return json(s);
  return graphql(s, st);
}

export const graphqlParser: StreamParser<GraphqlState> = {
  name: 'graphql',
  startState: () => ({ mode: 'none', depth: 0, block: false, request: false }),
  copyState: (st) => ({ ...st }),
  token,
  // A blank line ends a request (its body too) and a query whose braces
  // closed; one inside a query is its own.
  blankLine: (st) => {
    if (st.block) return;
    if (st.mode === 'body' || st.depth === 0) st.mode = 'none';
  },
  languageData: { commentTokens: { line: '#' } },
};

export const graphqlLanguage = StreamLanguage.define(graphqlParser);

// -- completion ---------------------------------------------------------------------------------

/** What completion knows of the connection. */
export interface GraphqlNames {
  /** Collections (and aliases) → their loaded properties. A tenant
   *  (`Collection/tenant`) isn't a GraphQL name: left out. */
  tables: Record<string, string[]>;
  /** The function catalog, when loaded: it says what the server has. */
  functions?: readonly FunctionInfo[] | null;
}

/** How far before the cursor the text is read. */
const LOOK_BACK = 20_000;

/** Where the unit around the end of `text` starts, and what it is. */
export function unitAt(text: string): { start: number; mode: GraphqlState['mode'] } {
  const st = graphqlParser.startState!(2);
  let start = 0;
  let offset = 0;
  const lines = text.split('\n');
  lines.forEach((line, i) => {
    const before = st.mode;
    if (!line.trim()) graphqlParser.blankLine!(st, 2);
    else {
      const s = new StringStream(line, 2, 2);
      // A new unit: a request line, or a query after a blank line.
      const wasNone = before === 'none';
      while (!s.eol()) {
        graphqlParser.token(s, st);
        s.start = s.pos;
      }
      if (wasNone || (st.mode === 'body' && REQUEST_LINE.test(line))) start = offset;
    }
    offset += line.length + (i < lines.length - 1 ? 1 : 0);
  });
  return { start, mode: st.mode };
}

interface Frame {
  kind: 'sel' | 'args' | 'obj' | 'list';
  /** The field a selection set or an argument list belongs to; the key an
   *  input object or a list is the value of. */
  owner: string | null;
  /** The key being given a value in an argument list or an input object. */
  key: string | null;
}

/** The frames open at the end of `text` (a GraphQL query's start up to the
 *  cursor), whether it ends inside a string, and the last name read. */
export function framesAt(text: string): { frames: Frame[]; inString: boolean; afterColon: boolean } {
  const frames: Frame[] = [];
  let lastName: string | null = null;
  let afterColon = false;
  let i = 0;
  const top = () => frames[frames.length - 1];
  while (i < text.length) {
    const c = text[i];
    if (c === '#') {
      const nl = text.indexOf('\n', i);
      if (nl < 0) return { frames, inString: false, afterColon };
      i = nl + 1;
      continue;
    }
    if (c === '"') {
      const block = text.startsWith('"""', i);
      let j = i + (block ? 3 : 1);
      let closed = false;
      while (j < text.length) {
        if (text[j] === '\\') {
          j += 2;
          continue;
        }
        if (block ? text.startsWith('"""', j) : text[j] === '"') {
          j += block ? 3 : 1;
          closed = true;
          break;
        }
        if (!block && text[j] === '\n') break;
        j++;
      }
      if (!closed) return { frames, inString: true, afterColon };
      afterColon = false;
      i = j;
      continue;
    }
    const name = /^[_A-Za-z]\w*/.exec(text.slice(i, i + 200));
    if (name) {
      lastName = name[0];
      afterColon = false;
      i += name[0].length;
      continue;
    }
    if (c === ':') {
      const f = top();
      if (f && f.kind !== 'sel') f.key = lastName;
      afterColon = true;
    } else if (c === ',') {
      const f = top();
      if (f && f.kind !== 'sel') f.key = null;
      afterColon = false;
    } else if (c === '(') {
      frames.push({ kind: 'args', owner: lastName, key: null });
      afterColon = false;
    } else if (c === '{') {
      const f = top();
      if (!f || f.kind === 'sel') frames.push({ kind: 'sel', owner: lastName, key: null });
      else frames.push({ kind: 'obj', owner: f.kind === 'list' ? f.owner : f.key, key: null });
      lastName = null;
      afterColon = false;
    } else if (c === '[') {
      const f = top();
      frames.push({ kind: 'list', owner: f?.kind === 'list' ? f.owner : (f?.key ?? null), key: null });
      afterColon = false;
    } else if (c === '}' || c === ')' || c === ']') {
      const f = frames.pop();
      // `C(…) {`: the selection belongs to C.
      lastName = c === ')' ? (f?.owner ?? null) : null;
      if (c !== ')') afterColon = false;
    } else if (!/\s/.test(c)) {
      afterColon = false;
    }
    i++;
  }
  return { frames, inString: false, afterColon };
}

/** The collection the frames are inside of (`Get { C(…) {` → C), and the
 *  operation it's under. */
function collectionOf(frames: Frame[]): { collection: string | null; operation: string | null; at: number } {
  for (let i = frames.length - 1; i >= 1; i--) {
    const f = frames[i];
    const parent = frames[i - 1];
    if ((f.kind === 'sel' || f.kind === 'args') && parent.kind === 'sel' && parent.owner && OPERATIONS.includes(parent.owner)) {
      return { collection: f.owner, operation: parent.owner, at: i };
    }
  }
  return { collection: null, operation: null, at: -1 };
}

export function graphqlCompletion(
  ctx: CompletionContext,
  names: GraphqlNames,
): { result: CompletionResult | null; needColumns: string[] } {
  const none = { result: null, needColumns: [] };
  const { doc } = ctx.state;
  const pos = ctx.pos;
  const from = doc.lineAt(Math.max(0, pos - LOOK_BACK)).from;
  const text = doc.sliceString(from, pos);
  const word = /[_A-Za-z]\w*$/.exec(text);
  const wordFrom = pos - (word ? word[0].length : 0);
  if (!word && !ctx.explicit) {
    // Right after `:`, `{`, `(` or `"` in GraphQL the list opens by itself.
    if (!/[:({"[]\s*$/.test(text.slice(-3))) return none;
  }
  const catalog = names.functions ?? null;
  const has = (n: string) => !catalog || catalog.some((f) => f.name === n);
  const collections = Object.keys(names.tables).filter((t) => /^[_A-Za-z]\w*$/.test(t));
  const result = (options: Completion[], start = wordFrom): CompletionResult | null =>
    options.length ? { from: start, options, validFor: /^\w*$/ } : null;
  const words = (list: string[], type: string, apply?: (n: string) => string): Completion[] =>
    list.filter(has).map((label) => ({ label, type, ...(apply ? { apply: apply(label) } : {}) }));

  const { start, mode } = unitAt(text);
  const line = doc.lineAt(pos);
  const lineText = line.text.slice(0, pos - line.from);
  const bareWord = /^\s*[A-Za-z]*$/.test(lineText);

  // A REST request: its method, then its path.
  if (REQUEST_LINE.test(line.text)) {
    if (bareWord) return { result: result(REST_METHODS.map((m) => ({ label: m, type: 'keyword', apply: `${m} ` }))), needColumns: [] };
    const path = /\s(\/\S*)$/.exec(lineText);
    if (!path) return none;
    const options: Completion[] = [
      ...PATHS,
      ...collections.flatMap((c) => [`/v1/schema/${c}`, `/v1/objects?class=${c}`]),
    ].map((p) => ({ label: p, type: 'text' }));
    return { result: { from: pos - path[1].length, options, validFor: /^\S*$/ }, needColumns: [] };
  }
  if (mode === 'body') {
    // In a body's `"class": "…"`: the collections.
    if (/"class"\s*:\s*"[_A-Za-z]*$/.test(lineText)) return { result: result(collections.map((c) => ({ label: c, type: 'class' }))), needColumns: [] };
    return none;
  }

  const { frames, inString, afterColon } = framesAt(text.slice(start));
  const top = frames[frames.length - 1];
  const { collection, operation, at } = collectionOf(frames);
  const props = collection ? names.tables[collection] : undefined;
  const needColumns = collection && collections.includes(collection) && !props?.length ? [collection] : [];

  // Inside `path: ["…`: the collection's properties.
  if (inString) {
    if (top?.kind === 'list' && top.owner === 'path' && collection) {
      const q = /"([_A-Za-z]\w*)?$/.exec(text);
      return { result: result((props ?? []).map((p) => ({ label: p, type: 'property' })), pos - (q?.[1]?.length ?? 0)), needColumns };
    }
    return none;
  }
  // Nothing open yet: a new unit, a request's method or a query.
  if (!top) {
    if (!bareWord) return none;
    const options: Completion[] = [
      ...REST_METHODS.map((m) => ({ label: m, type: 'keyword', apply: `${m} ` })),
      ...words(OPERATIONS, 'keyword').map((o) => ({ label: `{ ${o.label} }`, type: 'keyword', apply: `{ ${o.label} { ` })),
      { label: 'query', type: 'keyword', apply: 'query ' },
    ];
    return { result: result(options), needColumns: [] };
  }

  // A key's value.
  if ((top.kind === 'args' || top.kind === 'obj') && top.key && afterColon) {
    const values = VALUES[top.key];
    if (values) return { result: result(values.filter((v) => ENUMS.has(v) && (!OPERATORS.includes(v) || has(v))).map((v) => ({ label: v, type: 'enum' }))), needColumns: [] };
    return none;
  }

  if (top.kind === 'sel') {
    const parent = frames[frames.length - 2];
    // The query's root: the operations.
    if (frames.length === 1 || !parent) return { result: result(words(OPERATIONS, 'keyword')), needColumns: [] };
    if (top.owner && OPERATIONS.includes(top.owner)) {
      return { result: result(collections.map((c) => ({ label: c, type: 'class' }))), needColumns: [] };
    }
    if (top.owner === '_additional') return { result: result(words(ADDITIONAL, 'property')), needColumns: [] };
    if (top.owner === 'meta') return { result: result(words(['count'], 'property')), needColumns: [] };
    if (frames.length - 1 === at && collection) {
      const own = (props ?? []).map((p) => ({ label: p, type: 'property' }));
      const extra = operation === 'Aggregate' ? words(['meta', 'groupedBy'], 'keyword') : [{ label: '_additional', type: 'keyword' }];
      return { result: result([...own, ...extra]), needColumns };
    }
    // A property of an Aggregate: its figures.
    if (operation === 'Aggregate' && frames.length - 2 === at) return { result: result(words(FIGURES, 'property')), needColumns: [] };
    return none;
  }
  if (top.kind === 'args') {
    if (frames.length - 1 === at) return { result: result(words(ARGUMENTS, 'keyword', (n) => `${n}: `)), needColumns: [] };
    return none;
  }
  if (top.kind === 'obj') {
    const keys = INPUT_KEYS[top.owner ?? ''];
    if (keys) return { result: result(words(keys, 'property', (n) => `${n}: `)), needColumns: [] };
    return none;
  }
  return none;
}
