// Tests for the names offered in command consoles (commandCompletion.ts):
// Redis/Valkey/Dragonfly keys and search indexes, etcd keys, Ahnlich stores,
// where the command's arguments (from the engine's command catalog) take one.
// Run: `node --test src/composables/commandCompletion.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { EditorState } = await import('@codemirror/state');
const { CompletionContext } = await import('@codemirror/autocomplete');
const { commandNameCompletion } = await import('./commandCompletion.ts');

const C = (name, args = '') => ({ name, kind: 'command', args, returns: '', description: '', schema: '' });
const REDIS = [
  C('GET', 'key'), C('SET', 'key value [NX | XX] [GET] [EX seconds | PX milliseconds]'), C('DEL', 'key [key ...]'),
  C('HGETALL', 'key'), C('RENAME', 'key newkey'), C('LMOVE', 'source destination <LEFT | RIGHT> <LEFT | RIGHT>'),
  C('XREAD', '[COUNT count] [BLOCK milliseconds] STREAMS key [key ...] id [id ...]'), C('PING', '[message]'),
  C('OBJECT|ENCODING', 'key'), C('CLIENT|KILL', '[ip:port]'), C('FT.SEARCH', 'index query [NOCONTENT] [LIMIT offset num]'),
  C('EVAL', 'script numkeys [key [key ...]] [arg [arg ...]]'), C('KEYS', 'pattern'),
];
const ETCD = [
  C('get', '<key> [<range_end>] [--prefix] [--from-key] [--limit=N]'), C('put', '<key> <value> [--lease=<id>]'),
  C('del', '<key> [<range_end>] [--prefix]'), C('lease|grant', '<ttl>'),
];
const AHNLICH = [
  C('GETSTORE', 'store [SCHEMA schema]'), C('LISTSTOREENTRIES', 'store [LIMIT n]'), C('CREATESTORE', '[IF NOT EXISTS] store QUERYMODEL model'),
  C('GETKEY', '([input], ...) IN store [SCHEMA schema]'), C('GETSIMN', 'n WITH [input] USING algorithm IN store [WHERE (condition)]'),
  C('PING'),
];
const NAMES = { key: ['user:1', 'user:2', 'my key', '/app/config'], index: ['idx:users'], store: ['docs', 'images'] };

/** `‸` marks the cursor. */
function at(text, catalog = REDIS, names = NAMES) {
  const pos = text.indexOf('‸');
  assert.ok(pos >= 0, 'no cursor');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  return commandNameCompletion(new CompletionContext(EditorState.create({ doc }), pos, false), catalog, names);
}
const labels = (r) => (r ? r.options.map((o) => o.label) : null);

test('Redis: keys where a command takes a key', () => {
  assert.deepEqual(labels(at('GET ‸')), NAMES.key);
  assert.deepEqual(labels(at('get ‸')), NAMES.key);
  assert.deepEqual(labels(at('HGETALL us‸')), NAMES.key);
  assert.equal(at('HGETALL us‸').from, 8);
  assert.ok(at('HGETALL us‸').validFor.test('user:1'));
  assert.deepEqual(labels(at('DEL user:1 ‸')), NAMES.key);
  assert.deepEqual(labels(at('DEL a b c ‸')), NAMES.key);
  assert.deepEqual(labels(at('LMOVE ‸')), NAMES.key);
  assert.deepEqual(labels(at('LMOVE a ‸')), NAMES.key);
  assert.deepEqual(labels(at('OBJECT ENCODING ‸')), NAMES.key);
  assert.deepEqual(labels(at('XREAD COUNT 2 STREAMS ‸')), NAMES.key);
  assert.deepEqual(labels(at('PING\nGET ‸')), NAMES.key);
  assert.equal(at('GET ‸').kind, 'key');
});

test('Redis: the search index of FT commands', () => {
  const r = at('FT.SEARCH ‸');
  assert.deepEqual(labels(r), NAMES.index);
  assert.equal(r.kind, 'index');
});

test('Redis: no names where the argument is no key', () => {
  for (const text of ['‸', 'GE‸', 'SET k ‸', 'SET k v EX ‸', 'RENAME a ‸', 'LMOVE a b ‸', 'PING ‸', 'CLIENT KILL ‸', 'KEYS ‸', 'EVAL ‸', 'FT.SEARCH idx ‸', 'NOSUCH ‸', 'GET "us‸', '# GET ‸']) {
    assert.equal(at(text), null, text);
  }
});

test('a key with spaces or quotes goes in quoted', () => {
  const r = at('GET ‸');
  assert.equal(r.options.find((o) => o.label === 'my key').apply, '"my key"');
  assert.equal(r.options.find((o) => o.label === 'user:1').apply, undefined);
  assert.equal(at('GET ‸', REDIS, { key: ['say "hi"'] }).options[0].apply, '"say \\"hi\\""');
});

test('etcd: keys, flags skipped', () => {
  assert.deepEqual(labels(at('get ‸', ETCD)), NAMES.key);
  assert.deepEqual(labels(at('get /ap‸', ETCD)), NAMES.key);
  assert.equal(at('get /ap‸', ETCD).from, 4);
  assert.deepEqual(labels(at('get --prefix ‸', ETCD)), NAMES.key);
  assert.deepEqual(labels(at('del --prefix --limit=2 ‸', ETCD)), NAMES.key);
  for (const text of ['put /a ‸', 'lease grant ‸', 'get /a /b ‸']) assert.equal(at(text, ETCD), null, text);
});

test('Ahnlich: stores as the first argument and after IN', () => {
  assert.deepEqual(labels(at('GETSTORE ‸', AHNLICH)), NAMES.store);
  assert.deepEqual(labels(at('LISTSTOREENTRIES do‸', AHNLICH)), NAMES.store);
  assert.deepEqual(labels(at('GETKEY ([1.0, 2.0]) IN ‸', AHNLICH)), NAMES.store);
  assert.deepEqual(labels(at('GETSIMN 4 WITH [0.1, 0.2] USING cosinesimilarity IN do‸', AHNLICH)), NAMES.store);
  assert.equal(at('GETSTORE ‸', AHNLICH).kind, 'store');
  for (const text of ['CREATESTORE ‸', 'GETSTORE docs ‸', 'PING ‸', 'GETKEY ([1.0]) ‸']) assert.equal(at(text, AHNLICH), null, text);
});

test('the slot reached with no names known: empty options', () => {
  assert.deepEqual(at('GET ‸', REDIS, { key: [], index: [], store: [] }).options, []);
});

test('no catalog: nothing', () => {
  assert.equal(at('GET ‸', null), null);
});
