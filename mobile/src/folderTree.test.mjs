// Tests for the phone's connection folders (folderTree.ts): what each level
// shows, in the explorer's order, and the search across them. Run from
// mobile/: `node --test $(find src -name '*.test.mjs')` (Node 23.6+ strips
// the TypeScript types itself).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { connectionColor, folderLevel, folderPath, historyState, searchConnections, validPath } from './folderTree.ts';

const step = (id, name, order, color = null) => ({ id, name, order, color });
const CLI = step('cli', 'Clientes', 1, '#0a0');
const ACME = step('acme', 'ACME', 2);
const PROD = step('prod', 'Producción', 3, '#c00');
const INT = step('int', 'Internos', 0);
const conn = (id, name, folders = [], color = null) => ({
  id, name, engine: 'PostgreSQL', color, locks: false, processes: false, kill: false, monitor: false, folders,
});
// In the explorer's order, as the computer sends them.
const LIST = [
  conn('local', 'local'),
  conn('v-prod', 'ventas-prod', [CLI, ACME, PROD]),
  conn('v-dev', 'ventas-dev', [CLI, ACME]),
  conn('rep', 'reportes', [CLI, ACME], '#00f'),
  conn('wiki', 'wiki', [INT]),
  conn('crm', 'crm', [CLI, ACME, PROD]),
];
const names = (xs) => xs.map((x) => x.name);

test('the top level: its folders in the explorer order, then the loose connections', () => {
  const top = folderLevel(LIST, []);
  assert.deepEqual(names(top.folders), ['Internos', 'Clientes']);
  // Every connection inside, subfolders included.
  assert.deepEqual(top.folders.map((f) => f.count), [1, 4]);
  assert.deepEqual(names(top.connections), ['local']);
});

test('inside a folder: its subfolders, then its own connections in order', () => {
  const acme = folderLevel(LIST, ['cli', 'acme']);
  assert.deepEqual(names(acme.folders), ['Producción']);
  assert.equal(acme.folders[0].count, 2);
  assert.deepEqual(names(acme.connections), ['ventas-dev', 'reportes']);
  assert.deepEqual(names(folderLevel(LIST, ['cli']).folders), ['ACME']);
  assert.deepEqual(folderLevel(LIST, ['cli']).connections, []);
  assert.deepEqual(names(folderLevel(LIST, ['cli', 'acme', 'prod']).connections), ['ventas-prod', 'crm']);
});

test('a computer that sends no folders: one flat list', () => {
  const flat = LIST.map(({ folders: _, ...c }) => c);
  const top = folderLevel(flat, []);
  assert.deepEqual(top.folders, []);
  assert.equal(top.connections.length, LIST.length);
});

test('the path shown above a level and under a search result', () => {
  assert.deepEqual(names(folderPath(LIST, ['cli', 'acme'])), ['Clientes', 'ACME']);
  assert.deepEqual(folderPath(LIST, []), []);
});

test('a path that no longer exists falls back to the deepest part that does', () => {
  assert.deepEqual(validPath(LIST, ['cli', 'acme', 'gone']), ['cli', 'acme']);
  assert.deepEqual(validPath(LIST, ['gone', 'acme']), []);
  assert.deepEqual(validPath(LIST, ['cli', 'acme']), ['cli', 'acme']);
});

test('search: every folder, by name, ignoring case and accents', () => {
  assert.deepEqual(names(searchConnections(LIST, 'VENTAS')), ['ventas-prod', 'ventas-dev']);
  assert.deepEqual(names(searchConnections(LIST, 'reportés')), ['reportes']);
  assert.deepEqual(searchConnections(LIST, 'nada'), []);
});

test('a connection without its own color takes its nearest folder\'s', () => {
  assert.equal(connectionColor(LIST[1]), '#c00');
  assert.equal(connectionColor(LIST[2]), '#0a0');
  assert.equal(connectionColor(LIST[3]), '#00f');
  assert.equal(connectionColor(LIST[0]), null);
  assert.equal(connectionColor(LIST[4]), null);
});

test('the place pushed to the history is plain data the browser can copy', () => {
  // Vue hands the path over as a proxy, which history.pushState refuses
  // (DataCloneError): the back button then never went up a folder.
  const proxied = new Proxy(['cli', 'acme'], {});
  assert.throws(() => structuredClone({ path: proxied }));
  const place = historyState(proxied, true);
  assert.deepEqual(structuredClone(place), { path: ['cli', 'acme'], open: true });
});
