// Tests for the graph's names in Cypher completion
// (functionCompletion.cypherNameCompletion): labels, relationship types and
// properties where a pattern or an expression takes them.
// Run: `node --test src/composables/cypherCompletion.test.mjs` from web/.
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
const { cypherNameCompletion } = await import('./functionCompletion.ts');

const PROPS = { Person: ['name', 'born'], ACTED_IN: ['roles'], 'Big Thing': ['size'] };
const GRAPH = {
  labels: ['Person', 'Movie', 'Big Thing'],
  relationships: ['ACTED_IN', 'DIRECTED'],
  properties: (name) => PROPS[name],
};

/** `‸` marks the cursor. */
function at(text, graph = GRAPH) {
  const pos = text.indexOf('‸');
  assert.ok(pos >= 0, 'no cursor');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  return cypherNameCompletion(new CompletionContext(EditorState.create({ doc }), pos, false), graph);
}
const labels = (r) => (r.result ? r.result.options.map((o) => o.label) : null);
const LABELS = GRAPH.labels;
const RELS = GRAPH.relationships;

test('labels after a colon in a node pattern or a label predicate', () => {
  assert.deepEqual(labels(at('MATCH (n:‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (:‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (n:Person)-->(m:‸)')), LABELS);
  assert.deepEqual(labels(at('MATCH (n : ‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (n:Person:‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (n:Person|‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (n:Person&!‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (n) WHERE n:‸')), LABELS);
  assert.deepEqual(labels(at('CALL {\n  MATCH (n) WHERE n:‸')), LABELS);
  assert.deepEqual(labels(at('CREATE (p:‸')), LABELS);
  assert.deepEqual(labels(at('MATCH (a) RETURN a;\nMATCH (b:‸')), LABELS);
  const r = at('MATCH (n:Per‸').result;
  assert.equal(r.from, 9);
  assert.ok(r.validFor.test('Pers'));
  assert.ok(r.options.every((o) => o.type === 'class'));
});

test('relationship types after a colon in a relationship pattern', () => {
  assert.deepEqual(labels(at('MATCH (a)-[r:‸')), RELS);
  assert.deepEqual(labels(at('MATCH (a)-[:‸')), RELS);
  assert.deepEqual(labels(at('MATCH (a)<-[:ACTED_IN|‸')), RELS);
  assert.deepEqual(labels(at('MATCH (a)-[r:ACTED_IN|:‸')), RELS);
  assert.deepEqual(labels(at('MATCH (a) - [r :‸')), RELS);
  assert.ok(at('MATCH (a)-[r:‸').result.options.every((o) => o.type === 'type'));
});

test('a name that is no identifier goes in backticks', () => {
  const r = at('MATCH (n:‸').result;
  assert.equal(r.options.find((o) => o.label === 'Big Thing').apply, '`Big Thing`');
  assert.equal(r.options.find((o) => o.label === 'Person').apply, undefined);
});

test('properties after a variable bound to a label or a type', () => {
  assert.deepEqual(labels(at('MATCH (n:Person) RETURN n.‸')), ['name', 'born']);
  assert.deepEqual(labels(at('MATCH (n:Person) WHERE n.na‸')), ['name', 'born']);
  assert.deepEqual(labels(at('MATCH (n:Person)-[r:ACTED_IN]->(m) RETURN r.‸')), ['roles']);
  assert.deepEqual(labels(at('MATCH (n:`Big Thing`) RETURN n.‸')), ['size']);
  assert.equal(at('MATCH (n:Person) RETURN n.na‸').result.from, 26);
  assert.ok(at('MATCH (n:Person) RETURN n.‸').result.options.every((o) => o.type === 'property'));
});

test('property keys in a pattern\'s map', () => {
  assert.deepEqual(labels(at('MATCH (n:Person {‸')), ['name', 'born']);
  assert.deepEqual(labels(at("MATCH (n:Person {name: 'Tom', ‸")), ['name', 'born']);
  assert.deepEqual(labels(at('MATCH (a)-[r:ACTED_IN {‸')), ['roles']);
});

test('a label whose properties aren\'t loaded asks for them', () => {
  const r = at('MATCH (m:Movie) RETURN m.‸');
  assert.deepEqual(r.result.options, []);
  assert.equal(r.needColumns, 'Movie');
});

test('no names known yet: the slot is reached, empty, and asks for them', () => {
  const r = at('MATCH (n:‸', { labels: [], relationships: [], properties: () => undefined });
  assert.deepEqual(r.result.options, []);
  assert.equal(r.needNames, true);
});

test('nothing where no graph name goes', () => {
  for (const text of [
    'MATCH (n {name: ‸', 'RETURN {a: ‸', 'MATCH (n:Person {name: ‸', "RETURN 'n:‸", '// MATCH (n:‸', '/* (n:‸',
    'MATCH (n) RETURN n.‸', 'RETURN apoc.‸', 'RETURN date.‸', "MATCH (n:Person {name: '‸",
    'RETURN [x IN range(1, 3) | ‸', 'RETURN 1.‸', 'MATCH (n:Person) RETURN n.name.‸',
  ]) {
    const r = at(text);
    assert.equal(r.result, null, text);
  }
});
