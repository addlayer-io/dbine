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

test('only text that starts like a statement of the dialect is formatted; IDs, grid rows and messages stay as pasted', () => {
  for (const text of [
    'select a\nfrom t',
    '  -- why\n/* note */\nWITH c AS (select 1)\nselect * from c',
    '(select 1)\nunion (select 2)',
    'insert into t\nvalues (1)',
    'UPDATE t\nset a = 1',
    'delete from t\nwhere a = 1',
    'merge into t\nusing s on (1 = 1)',
    'create table t (\n  id int\n)',
    'alter table t\nadd c int',
    'drop table t;\ndrop table u;',
    'truncate table t;\nselect 1',
    'call p(1);\ncall p(2)',
    'grant select on t\nto u',
    'revoke select on t\nfrom u',
    'values (1),\n(2)',
    'declare x int;\nbegin\n  null;\nend;',
  ]) {
    assert.equal(shouldFormatPaste(text, 'postgres'), true, text);
  }
  assert.equal(shouldFormatPaste('exec p 1\nexec p 2', 'mssql'), true);
  assert.equal(shouldFormatPaste('pragma table_info(t);\nselect 1', 'sqlite'), true);
  assert.equal(shouldFormatPaste('from t\nselect a', 'duckdb'), true);
  for (const text of [
    '1001\n1002\n1003',
    'id\tname\n1\tAna\n2\tLuis',
    "'a',\n'b',\n'c'",
    'Hello team,\nplease run this tomorrow',
    '{\n  "a": 1\n}',
    'a = 1\nand b = 2',
    'Error: relation users does not exist\nLINE 1: select * from users',
    'ERROR:  syntax error at or near "selec"\nLINE 1: selec 1',
    'Update: the job failed\nselect 1',
    'C:\\Users\\me\\file.sql\n/var/log/x',
  ]) {
    assert.equal(shouldFormatPaste(text, 'postgres'), false, text);
  }
  // A dialect's own statements only count on that dialect.
  assert.equal(shouldFormatPaste('exec p 1\nexec p 2', 'postgres'), false);
  assert.equal(shouldFormatPaste('from t\nselect a', 'postgres'), false);
});
