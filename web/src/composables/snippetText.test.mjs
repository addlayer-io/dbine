// Tests for text inside snippet templates (snippetText.ts), checked against
// CodeMirror's own snippet parser. Run: `node --test src/composables/snippetText.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { EditorState } = await import('@codemirror/state');
const { snippet } = await import('@codemirror/autocomplete');
const { snippetField, snippetLiteral } = await import('./snippetText.ts');

/** What inserting `template` writes, and the fields' texts in order. */
function insert(template) {
  let state = EditorState.create({ doc: '' });
  const view = { get state() { return state; }, dispatch(tr) { state = tr.state ?? state.update(tr).state; } };
  snippet(template)(view, null, 0, 0);
  return { text: state.doc.toString(), selected: state.sliceDoc(state.selection.main.from, state.selection.main.to) };
}

test('any text reads back as itself from a template', () => {
  for (const text of ['plain', 'a{b}', '${y}', '#{z}', 'x\\', 'a\\{b', 'a\\\\}c', '\\', '{', '}']) {
    assert.equal(insert(snippetLiteral(text)).text, text, text);
    assert.equal(insert(`(${snippetLiteral(text)}) = 1`).text, `(${text}) = 1`, text);
  }
});

test('a field shows its name, whatever it holds', () => {
  for (const [name, shown] of [['a', 'a'], ['a{b}', 'a{b}'], ['${y}', '${y}'], ['x\\', 'x'], ['a\\b', 'a\\b'], ['', '']]) {
    const r = insert(`f(${snippetField(name)}, 2)`);
    assert.equal(r.text, `f(${shown}, 2)`, name);
    assert.equal(r.selected, shown, name);
  }
});
