// Tests for "Formatear" on a project's folder or files (bulkFormat.ts): which
// files it takes, and what it does with each one, over an in-memory project
// (nothing is written to disk). Run: `node --test
// src/composables/bulkFormat.test.mjs` from web/ (Node 23.6+ strips the
// TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// bulkFormat.ts imports its siblings without an extension (as Vite does):
// resolve them to the .ts files. Texts come back as their keys.
register('data:text/javascript,' + encodeURIComponent(`
const stubs = {
  '../stores/settings': 'export const useSettingsStore = () => ({ get: (k, d) => d, set() {} });',
  './i18nLabels': 'export const rt = (k) => k;',
};
export async function resolve(spec, ctx, next) {
  if (stubs[spec]) return { url: 'data:text/javascript,' + encodeURIComponent(stubs[spec]), shortCircuit: true };
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { collectFiles, fileFormatTarget, formatFiles, keepsClientCommands, splitByGit } = await import('./bulkFormat.ts');
const { formatCode } = await import('./formatCode.ts');
const { unsavedFileId, unsavedInAnyWindow } = await import('./unsavedFiles.ts');

const entry = (path, o = {}) => ({ name: path.split('/').pop(), path, is_dir: false, symlink: false, size: 1, ignored: false, ...o });
const dir = (path, o = {}) => entry(path, { is_dir: true, ...o });
/** An in-memory project: reads give a hash of the text, writes check it as the backend does. */
function memoryIo(disk) {
  const hash = (t) => `h${t.length}:${t}`;
  return {
    listDir: async () => [],
    readFile: async (path) => {
      if (disk[path] === undefined) throw new Error('no existe');
      return { path, text: disk[path], eol: 'lf', bom: false, mtime_ms: 0, size: disk[path].length, hash: hash(disk[path]) };
    },
    writeFile: async (a) => {
      if (hash(disk[a.path]) !== a.expectedHash) return { written: false, conflict: true, stat: {} };
      disk[a.path] = a.text;
      return { written: true, conflict: false, stat: {} };
    },
  };
}
const fmt = (text) => formatCode(text, 'sql', 'postgres');

test('a folder: only its SQL and CQL scripts, never ignored entries, symlinks or the manifest', async () => {
  const tree = {
    '': [dir('db'), entry('.dbine.json'), entry('README.md'), entry('a.sql'), entry('l.sql', { symlink: true })],
    db: [dir('db/old', { ignored: true }), entry('db/b.psql'), entry('db/c.cql'), entry('db/d.json'), entry('db/e.redis'), entry('db/f.sql', { ignored: true })],
    'db/old': [entry('db/old/x.sql')],
  };
  const listDir = async (d) => tree[d] ?? [];
  assert.deepEqual(await collectFiles([dir('')], listDir), ['a.sql', 'db/b.psql', 'db/c.cql']);
  // An ignored file picked by hand counts; a folder and a file inside it give no duplicates.
  assert.deepEqual(
    await collectFiles([entry('db/f.sql', { ignored: true }), dir('db'), entry('db/b.psql'), entry('a.sql'), entry('.dbine.json')], listDir),
    ['a.sql', 'db/b.psql', 'db/c.cql', 'db/f.sql'],
  );
});

test('each file is reported: changed, unchanged, unsaved tab, conflict, parse error; one bad file does not stop the rest', async () => {
  const disk = { 'a.sql': 'select 1 from t\n', 'b.sql': 'select\n  1\nfrom\n  t\n', 'c.sql': 'select 2 from u', 'd.sql': 'select 3 from v', 'e.sql': 'select ((( from' };
  const io = memoryIo(disk);
  const write = io.writeFile;
  io.writeFile = async (a) => {
    if (a.path === 'd.sql') disk['d.sql'] = 'changed meanwhile';
    return write(a);
  };
  const done = [];
  const s = await formatFiles(Object.keys(disk), io, fmt, { isUnsaved: (p) => p === 'c.sql', progress: (n) => done.push(n) });
  assert.deepEqual(s.changed, ['a.sql']);
  assert.equal(s.unchanged, 1);
  assert.deepEqual(s.skipped.map((x) => [x.path, x.reason]), [['c.sql', 'unsaved'], ['d.sql', 'conflict'], ['e.sql', 'failed']]);
  assert.match(s.skipped[2].detail, /Parse error/);
  assert.equal(disk['a.sql'], 'select\n  1\nfrom\n  t\n');
  assert.equal(disk['c.sql'], 'select 2 from u');
  assert.equal(disk['d.sql'], 'changed meanwhile');
  assert.deepEqual(done, [1, 2, 3, 4, 5]);
  assert.equal(s.cancelled, false);
});

test('a second run changes nothing: each file keeps its final newline', async () => {
  const disk = { 'a.sql': 'select 1 from t\n', 'b.sql': 'select 2 from u' };
  const io = memoryIo(disk);
  assert.deepEqual((await formatFiles(['a.sql', 'b.sql'], io, fmt, { isUnsaved: () => false })).changed, ['a.sql', 'b.sql']);
  assert.equal(disk['b.sql'], 'select\n  2\nfrom\n  u');
  const again = await formatFiles(['a.sql', 'b.sql'], io, fmt, { isUnsaved: () => false });
  assert.deepEqual(again.changed, []);
  assert.equal(again.unchanged, 2);
});

test('cancelled before a file: nothing more is read', async () => {
  const disk = { 'a.sql': 'select 1 from t' };
  const s = await formatFiles(['a.sql'], memoryIo(disk), fmt, { isUnsaved: () => false, cancelled: () => true });
  assert.equal(s.cancelled, true);
  assert.deepEqual(s.changed, []);
  assert.equal(disk['a.sql'], 'select 1 from t');
});

test("each file formats as its tab would: the project's engine when the extension fits it, else by extension", () => {
  const mssql = { id: 'sqlserver', language: 'sql', dialect: 'mssql' };
  const mongo = { id: 'mongodb', language: 'json', dialect: '' };
  assert.deepEqual(fileFormatTarget('sql', mssql), { language: 'sql', dialect: 'mssql', useConnection: true });
  assert.deepEqual(fileFormatTarget('sql', mongo), { language: 'sql', dialect: '', useConnection: false });
  assert.deepEqual(fileFormatTarget('cql', undefined), { language: 'cql', dialect: '', useConnection: false });
  assert.deepEqual(fileFormatTarget('psql', undefined), { language: 'sql', dialect: '', useConnection: false });
});

test('a file with unsaved edits in any DBine window is never written', async () => {
  const disk = { 'a.sql': 'select 1 from t', 'b.sql': 'select 2 from u' };
  // What every window reports (the backend's files_unsaved_all): another window has b.sql edited.
  const reported = [
    { label: 'win-2', id: unsavedFileId('p1', 'b.sql'), title: 'Ventas › b.sql' },
    { label: 'main', id: 'tab-9', title: 'Notebook' },
  ];
  const s = await formatFiles(['a.sql', 'b.sql'], memoryIo(disk), fmt, { isUnsaved: async (p) => unsavedInAnyWindow(reported, 'p1', p) });
  assert.deepEqual(s.changed, ['a.sql']);
  assert.deepEqual(s.skipped.map((x) => [x.path, x.reason]), [['b.sql', 'unsaved']]);
  assert.equal(disk['b.sql'], 'select 2 from u');
  // The same path in another project is another file.
  assert.equal(unsavedInAnyWindow(reported, 'p2', 'b.sql'), false);
});

test('git can take back only tracked files with nothing uncommitted: the rest are set apart', () => {
  const st = {
    git: true, is_repo: true, truncated: false,
    changes: [{ path: 'b.sql', mark: 'M' }, { path: 'c.sql', mark: 'U' }, { path: 'd.sql', mark: 'A' }],
  };
  assert.deepEqual(splitByGit(['a.sql', 'b.sql', 'c.sql', 'd.sql', 'e.sql'], st, new Set(['e.sql'])), {
    safe: ['a.sql'],
    risky: ['b.sql', 'c.sql', 'd.sql', 'e.sql'], // modified, untracked, added, ignored
  });
  // No repository, no git, or a status cut short: git can't vouch for any file.
  for (const bad of [null, { ...st, is_repo: false }, { ...st, git: false }, { ...st, truncated: true }]) {
    assert.deepEqual(splitByGit(['a.sql'], bad, new Set()), { safe: [], risky: ['a.sql'] });
  }
});

test('a file set apart is reported and never read or written', async () => {
  const disk = { 'a.sql': 'select 1 from t', 'b.sql': 'select 2 from u' };
  const io = memoryIo(disk);
  const read = io.readFile;
  const reads = [];
  io.readFile = async (p) => { reads.push(p); return read(p); };
  const s = await formatFiles(['a.sql', 'b.sql'], io, fmt, { isUnsaved: () => false, uncommitted: (p) => p === 'b.sql' });
  assert.deepEqual(s.changed, ['a.sql']);
  assert.deepEqual(s.skipped, [{ path: 'b.sql', reason: 'uncommitted' }]);
  assert.deepEqual(reads, ['a.sql']);
  assert.equal(disk['b.sql'], 'select 2 from u');
});

test("scripts with client commands the formatter would lose are skipped: DELIMITER, SQL*Plus's / and SET, psql, sqlcmd", async () => {
  const disk = {
    'p.sql': 'DELIMITER $$\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\nEND$$\nDELIMITER ;\n',
    'o.sql': 'select a from t\n/\n',
    's.sql': 'SET SERVEROUTPUT ON\nselect 1 from dual;\n',
    'k.sql': 'select 1 from t\n',
  };
  const s = await formatFiles(Object.keys(disk), memoryIo(disk), fmt, { isUnsaved: () => false });
  assert.deepEqual(s.changed, ['k.sql']);
  assert.deepEqual(s.skipped.map((x) => [x.path, x.reason]), [['p.sql', 'directives'], ['o.sql', 'directives'], ['s.sql', 'directives']]);
  assert.equal(disk['p.sql'], 'DELIMITER $$\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\nEND$$\nDELIMITER ;\n');
  assert.equal(disk['o.sql'], 'select a from t\n/\n');
  // Commands that stay on their own lines are fine; SQL that looks like them isn't one.
  assert.equal(keepsClientCommands('begin null; end;\n/\n@@next.sql\n', 'begin\n  null;\nend;\n/\n@@next.sql\n'), true);
  assert.equal(keepsClientCommands('\\set x 1\n:setvar db x\nselect 1', '\\set x 1 :setvar db x select 1'), false);
  assert.equal(keepsClientCommands('create procedure p\n  @a int\nas select 1', 'create procedure p @a int as\nselect\n  1'), true);
  assert.equal(keepsClientCommands('select * from t\nmatch_recognize (\n  define a as x > 1\n)', 'select\n  *\nfrom\n  t match_recognize (define a as x > 1)'), true);
});
