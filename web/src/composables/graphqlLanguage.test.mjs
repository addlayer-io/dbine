// Tests for GraphQL in the editor (graphqlLanguage.ts): highlighting of
// GraphQL queries and REST requests in one console, and completion of the
// collections, properties, arguments, keys and operators. Run:
// `node --test src/composables/graphqlLanguage.test.mjs` from web/ (Node
// 23.6+ strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { EditorState } = await import('@codemirror/state');
const { CompletionContext } = await import('@codemirror/autocomplete');
const { StringStream } = await import('@codemirror/language');
const { graphqlCompletion, graphqlLanguage, graphqlParser, unitAt, framesAt } = await import('./graphqlLanguage.ts');

// -- highlighting ---------------------------------------------------------------------------------

/** Each line's tokens as [text, style], blanks left out. */
function tokens(doc) {
  const st = graphqlParser.startState(2);
  const out = [];
  for (const line of doc.split('\n')) {
    if (!line.trim()) {
      graphqlParser.blankLine(st, 2);
      continue;
    }
    const s = new StringStream(line, 2, 2);
    while (!s.eol()) {
      const style = graphqlParser.token(s, st);
      const text = s.current();
      if (text.trim()) out.push([text, style]);
      s.start = s.pos;
    }
  }
  return out;
}
const styleOf = (doc, text) => tokens(doc).find(([t]) => t === text)?.[1];

test('a GraphQL query: operations, collections, fields, arguments, enums and comments', () => {
  const q = '# the news\n{ Get { Article(limit: 2, where: {path: ["n"], operator: GreaterThan, valueInt: 3}) { title _additional { id } } } }';
  assert.equal(styleOf(q, '# the news'), 'comment');
  assert.equal(styleOf(q, 'Get'), 'keyword');
  assert.equal(styleOf(q, 'Article'), 'typeName');
  assert.equal(styleOf(q, 'limit'), 'propertyName');
  assert.equal(styleOf(q, '2'), 'number');
  assert.equal(styleOf(q, '"n"'), 'string');
  assert.equal(styleOf(q, 'GreaterThan'), 'atom');
  assert.equal(styleOf(q, 'title'), 'propertyName');
  assert.equal(styleOf(q, '{'), 'bracket');
  assert.equal(graphqlLanguage.name, 'graphql');
  assert.deepEqual(graphqlParser.languageData.commentTokens, { line: '#' });
});

test('query words, variables, directives, block strings and fragments', () => {
  const q = 'query Q($n: Int) @cached {\n  Get { A(limit: $n) { ...F } }\n}\nfragment F on A { x }';
  assert.equal(styleOf(q, 'query'), 'keyword');
  assert.equal(styleOf(q, '$n'), 'variableName.special');
  assert.equal(styleOf(q, '@cached'), 'meta');
  assert.equal(styleOf(q, '...'), 'operator');
  assert.equal(styleOf(q, 'fragment'), 'keyword');
  assert.equal(styleOf(q, 'on'), 'keyword');
  const b = '{ Get { A(hybrid: {query: """two\nlines"""}) { x } } }';
  assert.deepEqual(tokens(b).filter(([, s]) => s === 'string').map(([t]) => t), ['"""two', 'lines"""']);
});

test('a REST request: its method, its path and its JSON body, until a blank line', () => {
  const r = 'POST /v1/objects?consistency_level=ONE\n{"class": "Article", "properties": {"n": 1, "ok": true, "x": null}}\n\n{ Get { Article { n } } }';
  assert.equal(styleOf(r, 'POST'), 'keyword');
  assert.equal(styleOf(r, '/v1/objects?consistency_level=ONE'), 'string.special');
  assert.equal(styleOf(r, '"class"'), 'propertyName');
  assert.equal(styleOf(r, '"Article"'), 'string');
  assert.equal(styleOf(r, '1'), 'number');
  assert.equal(styleOf(r, 'true'), 'bool');
  assert.equal(styleOf(r, 'null'), 'null');
  // After the blank line, GraphQL again.
  assert.equal(styleOf(r, 'Get'), 'keyword');
  // A request right after a query's closing brace starts its own unit.
  assert.equal(styleOf('{ Get { A { x } } }\nGET /v1/schema', 'GET'), 'keyword');
  // A blank line inside a query's braces is the query's own.
  const q = '{\n  Get {\n\n    A { x }\n  }\n}';
  assert.equal(styleOf(q, 'A'), 'typeName');
});

test('units and frames', () => {
  const text = 'GET /v1/schema\n\n{ Get { A(where: {operator: ';
  const u = unitAt(text);
  assert.equal(u.mode, 'graphql');
  assert.equal(text.slice(u.start), '{ Get { A(where: {operator: ');
  assert.deepEqual(unitAt('POST /v1/objects\n{"class": "A"').mode, 'body');
  const f = framesAt('{ Get { A(where: {operator: ');
  assert.deepEqual(f.frames.map((x) => [x.kind, x.owner]), [['sel', null], ['sel', 'Get'], ['args', 'A'], ['obj', 'where']]);
  assert.equal(f.frames[3].key, 'operator');
  assert.ok(f.afterColon);
  // `C(…) {`: the selection set belongs to C.
  const g = framesAt('{ Get { A(limit: 1) { ');
  assert.deepEqual(g.frames.map((x) => x.owner), [null, 'Get', 'A']);
  assert.ok(framesAt('{ Get { A(where: {path: ["ti').inString);
});

// -- completion ---------------------------------------------------------------------------------

const CATALOG = [
  'Get', 'Aggregate', 'Explore', 'where', 'limit', 'offset', 'after', 'sort', 'tenant', 'nearVector', 'nearObject', 'hybrid', 'bm25', 'groupBy',
  'path', 'operator', 'operands', 'valueText', 'valueInt', 'Equal', 'NotEqual', 'GreaterThan', 'And', 'Or', 'Like', 'IsNull', 'ContainsAny',
  'id', 'vector', 'vectors', 'distance', 'certainty', 'score', 'meta', 'count', 'mean', 'topOccurrences', 'vector', 'order', 'asc', 'desc', 'query', 'alpha',
].map((name) => ({ name, kind: 'operator', args: '', returns: '', description: '', schema: '' }));

const NAMES = {
  tables: { Article: ['title', 'n', 'by'], Author: [], 'Article/acme': ['title'] },
  functions: CATALOG,
};

/** `‸` marks the cursor. */
function complete(text, { names = NAMES, explicit = false } = {}) {
  const pos = text.indexOf('‸');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  const state = EditorState.create({ doc });
  return graphqlCompletion(new CompletionContext(state, pos, explicit), names);
}
const labels = (r) => (r.result ? r.result.options.map((o) => o.label) : []);
const option = (r, label) => r.result.options.find((o) => o.label === label);

test('the operations at the root, then the collections (never a tenant)', () => {
  assert.deepEqual(labels(complete('{ G‸')), ['Get', 'Aggregate', 'Explore']);
  assert.deepEqual(labels(complete('{ Get { A‸')), ['Article', 'Author']);
  assert.deepEqual(labels(complete('{ Aggregate { ‸', { explicit: true })), ['Article', 'Author']);
});

test("a collection's arguments, then each argument's keys and values", () => {
  const args = labels(complete('{ Get { Article(li‸'));
  assert.ok(args.includes('limit') && args.includes('where') && args.includes('hybrid'), args);
  // Not in the catalog: this server has no vectorizer module.
  assert.ok(!args.includes('nearText'), args);
  assert.equal(option(complete('{ Get { Article(li‸'), 'limit').apply, 'limit: ');
  assert.deepEqual(labels(complete('{ Get { Article(where: {o‸')), ['path', 'operator', 'operands', 'valueText', 'valueInt']);
  assert.deepEqual(
    labels(complete('{ Get { Article(where: {path: ["n"], operator: ‸', { explicit: true })),
    ['Equal', 'NotEqual', 'GreaterThan', 'Like', 'IsNull', 'ContainsAny', 'And', 'Or'],
  );
  assert.deepEqual(labels(complete('{ Get { Article(where: {operator: And, operands: [{pa‸')), ['path', 'operator', 'operands', 'valueText', 'valueInt']);
  assert.deepEqual(labels(complete('{ Get { Article(hybrid: {q‸')), ['query', 'alpha', 'vector']);
  assert.deepEqual(labels(complete('{ Get { Article(sort: [{path: ["n"], order: ‸', { explicit: true })), ['asc', 'desc']);
});

test("the collection's properties inside its braces and in path, and _additional's fields", () => {
  const r = complete('{ Get { Article { t‸');
  assert.deepEqual(labels(r), ['title', 'n', 'by', '_additional']);
  assert.deepEqual(r.needColumns, []);
  // Properties not loaded yet: asked for.
  assert.deepEqual(complete('{ Get { Author { ‸', { explicit: true }).needColumns, ['Author']);
  assert.deepEqual(labels(complete('{ Get { Article(where: {path: ["ti‸')), ['title', 'n', 'by']);
  assert.deepEqual(labels(complete('{ Get { Article { _additional { ‸', { explicit: true })), ['id', 'vector', 'vectors', 'distance', 'certainty', 'score']);
  // In an Aggregate: meta, and a property's figures.
  assert.ok(labels(complete('{ Aggregate { Article { m‸')).includes('meta'));
  assert.deepEqual(labels(complete('{ Aggregate { Article { meta { ‸', { explicit: true })), ['count']);
  assert.deepEqual(labels(complete('{ Aggregate { Article { n { m‸')), ['count', 'mean', 'topOccurrences']);
});

test('without the catalog, everything Weaviate has', () => {
  const r = complete('{ Get { Article(n‸', { names: { tables: NAMES.tables, functions: null } });
  assert.ok(labels(r).includes('nearText') && labels(r).includes('nearVector'));
});

test('REST: methods at a new unit, paths after the method, collections in "class"', () => {
  const fresh = labels(complete('{ Get { A { x } } }\n\nG‸'));
  assert.ok(fresh.includes('GET') && fresh.includes('{ Get }'), fresh);
  const paths = complete('GET /v1/sch‸');
  assert.ok(labels(paths).includes('/v1/schema') && labels(paths).includes('/v1/schema/Article'), labels(paths));
  assert.equal(paths.result.from, 4);
  assert.deepEqual(labels(complete('POST /v1/objects\n{"class": "Ar‸')), ['Article', 'Author']);
  // Elsewhere in a body, nothing.
  assert.equal(complete('POST /v1/objects\n{"properties": {"t‸').result, null);
});

test('nothing in comments and plain strings', () => {
  assert.equal(complete('# Get { A‸').result, null);
  assert.equal(complete('{ Get { Article(where: {path: ["n"], operator: Like, valueText: "ti‸').result, null);
});

// -- the rest of the editor with GraphQL ----------------------------------------------------------

const { lexSyntax, lexRegions } = await import('./sqlLexer.ts');
const { commentMarkers } = await import('./resultNames.ts');
const { paramMarkers, hasNull, paramLiteral } = await import('./queryParams.ts');
const { snippetFamily } = await import('./snippets.ts');

test('the shared lexer, comment names, parameters and snippets know GraphQL', () => {
  const syn = lexSyntax('graphql', '');
  assert.equal(syn.hashComment, true);
  assert.equal(syn.slashComment, false);
  assert.equal(syn.dashComment, false);
  const regions = lexRegions('# a {x}\n{ Get { A(where: {valueText: "# not"}) { x } } }', syn);
  assert.ok(regions.some((r) => r.kind === 'comment'), JSON.stringify(regions));
  assert.ok(regions.some((r) => r.kind === 'string'), JSON.stringify(regions));
  // `# name` above a query names its result.
  assert.deepEqual(commentMarkers('graphql', ''), ['#']);
  // `key:value` is GraphQL's syntax: no `:name` parameters in the editor.
  const target = { language: 'graphql', dialect: '', driverId: 'weaviate' };
  assert.equal(paramMarkers(target), null);
  assert.ok(hasNull(target));
  assert.equal(paramLiteral({ type: 'null', value: '' }, target), 'null');
  assert.equal(paramLiteral({ type: 'date', value: '2026-10-18' }, target), '"2026-10-18T00:00:00Z"');
  assert.equal(paramLiteral({ type: 'text', value: 'a"b' }, target), '"a\\"b"');
  // No snippet set fits Weaviate's console (never SQL's).
  assert.equal(snippetFamily({ id: 'weaviate', language: 'graphql', dialect: '' }), null);
});
