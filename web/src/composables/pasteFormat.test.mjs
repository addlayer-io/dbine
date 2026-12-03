// Tests for format on paste (pasteFormat.ts): which pastes may be formatted,
// on a CodeMirror state with the SQL language. Run:
// `node --test src/composables/pasteFormat.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { EditorSelection, EditorState } from '@codemirror/state';
import { StandardSQL } from '@codemirror/lang-sql';

const { pasteRange, shouldFormatPaste } = await import('./pasteFormat.ts');

test('format on paste: only text of several lines, up to the cap', () => {
  assert.equal(shouldFormatPaste('select 1'), false);
  assert.equal(shouldFormatPaste('select 1\n'), false);
  assert.equal(shouldFormatPaste('select 1\nfrom t'), true);
  assert.equal(shouldFormatPaste('select 1\r\nfrom t'), true);
  assert.equal(shouldFormatPaste('select 1\nfrom t\n'.repeat(10_000)), false); // 160,000 characters
});

test('a paste inside a string or a comment, or with several cursors, is a plain paste', () => {
  const at = (doc, anchor, head = anchor) => EditorState.create({ doc, selection: { anchor, head }, extensions: [StandardSQL.extension] });
  assert.deepEqual(pasteRange(at('select  from t', 7)), { from: 7, to: 7 });
  assert.deepEqual(pasteRange(at('select 1 from t', 7, 8)), { from: 7, to: 8 });
  assert.equal(pasteRange(at("select 'abc' from t", 9)), null);
  assert.equal(pasteRange(at('select 1 /* note */', 12)), null);
  assert.equal(pasteRange(at('select 1 -- note', 14)), null);
  const multi = EditorState.create({
    doc: 'a\nb',
    selection: EditorSelection.create([EditorSelection.cursor(0), EditorSelection.cursor(2)]),
    extensions: [EditorState.allowMultipleSelections.of(true)],
  });
  assert.equal(pasteRange(multi), null);
});
