// Tests for slashCommands.ts. Run: `node --test src/composables/slashCommands.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { SLASH_COMMANDS, slashAvailable, slashTyping, slashRun } from './slashCommands.ts';

test('the menu opens only on an otherwise empty line, after the slash and a letter', () => {
  assert.deepEqual(slashTyping('/a', false), { from: 0, word: 'a' });
  assert.deepEqual(slashTyping('   /exp', false), { from: 3, word: 'exp' });
  // A lone slash is a Oracle/SQL*Plus run, or the start of anything else: nothing.
  assert.equal(slashTyping('/', false), null);
  assert.equal(slashTyping('  /', false), null);
  // Unless the shortcut asked for the menu.
  assert.deepEqual(slashTyping('/', true), { from: 0, word: '' });
});

test('slashes inside code never open the menu', () => {
  assert.equal(slashTyping('select 1 /a', false), null);
  assert.equal(slashTyping('-- /ai', false), null);
  assert.equal(slashTyping('/* /ai', false), null);
  assert.equal(slashTyping('/*', false), null);
  assert.equal(slashTyping('//ai', false), null);
  assert.equal(slashTyping('/ai ', false), null);
  assert.equal(slashTyping('/1', false), null);
  assert.equal(slashTyping('a/b', false), null);
});

test('Enter runs a typed command, and /ai only with a request', () => {
  assert.deepEqual(slashRun('/ai orders of last month'), { id: 'ai', arg: 'orders of last month' });
  assert.deepEqual(slashRun('  /ai   top 10 customers  '), { id: 'ai', arg: 'top 10 customers' });
  assert.equal(slashRun('/ai'), null);
  assert.equal(slashRun('/ai   '), null);
  assert.deepEqual(slashRun('/explain'), { id: 'explain', arg: '' });
  assert.deepEqual(slashRun('/format '), { id: 'format', arg: '' });
  // The others take no request, and what isn't a command stays text.
  assert.equal(slashRun('/explain this'), null);
  assert.equal(slashRun('/nope'), null);
  assert.equal(slashRun('select 1 /ai x'), null);
  assert.equal(slashRun('/'), null);
});

test('every command is offered once', () => {
  const ids = SLASH_COMMANDS.map((c) => c.id);
  assert.deepEqual(ids, ['ai', 'explain', 'fix', 'optimize', 'format', 'plan']);
  assert.equal(new Set(ids).size, ids.length);
  assert.deepEqual(SLASH_COMMANDS.filter((c) => c.arg).map((c) => c.id), ['ai']);
});

test('consoles where a slash starts a line are left alone', () => {
  for (const id of ['elasticsearch', 'opensearch', 'opendistro', 'solr', 'qdrant', 'chroma', 'pinecone', 'couchdb', 'milvus', 'faiss']) {
    assert.equal(slashAvailable(id, ''), false, id);
  }
  assert.equal(slashAvailable('oracle', 'oracle'), false);
  assert.equal(slashAvailable('postgres', 'postgres'), true);
  assert.equal(slashAvailable('mongodb', ''), true);
  assert.equal(slashAvailable('', ''), true);
});
