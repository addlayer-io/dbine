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
const { collectFiles, fileFormatTarget, formatFiles } = await import('./bulkFormat.ts');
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
