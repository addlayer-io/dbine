// Run: `node --test src/stores/companyData.test.mjs` from web/ (Node 23.6+).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { databaseLost, forgetStored, isCompanyId, toolLine, usedCompany, usedLost, withoutCompanyChats, withoutLostChats } from './companyData.ts';

const lostB = { connections: [], databases: [{ connection_id: 'ent-a', databases: ['B'], keep: null }] };

test('a chat goes with a database only a tool read', () => {
  const chat = (database) => [
    { company: true, companyConnection: 'ent-a', companyDatabase: 'A' },
    { company: true, companyConnection: 'ent-a', companyDatabase: 'A', tools: [toolLine({ label: 'q', ok: true, database })] },
  ];
  assert.equal(usedLost(chat('B'), lostB), true);
  assert.equal(usedLost(chat('C'), lostB), false);
  assert.equal(usedLost(chat(undefined), lostB), false, 'a call that read nothing');
});

/** The sealed slots as `forgetStored` sees them. */
function kept({ available = true, primary = true } = {}) {
  const company = { company: true, companyConnection: 'ent-a', companyDatabase: 'B' };
  const state = { archive: [{ id: 'x', messages: [company] }, { id: 'y', messages: [{}] }], conversation: [company] };
  return {
    state,
    store: {
      primary,
      archive: async () => ({ available, list: state.archive }),
      setArchive: async (list) => { state.archive = list; return true; },
      conversation: async () => ({ available, messages: state.conversation }),
      deleteConversation: async () => { state.conversation = []; return true; },
    },
  };
}

test('a pending loss takes the kept chats, and only then is it acknowledged', async () => {
  for (const loss of [{ id: '1', all: true, connections: [], databases: [] }, { id: '2', all: false, ...lostB }]) {
    const { state, store } = kept();
    assert.equal(await forgetStored(loss, store), true);
    assert.deepEqual(state.archive.map((c) => c.id), ['y']);
    assert.deepEqual(state.conversation, []);
  }
  const loss = { id: '3', all: true, connections: [], databases: [] };
  assert.equal(await forgetStored(loss, kept({ available: false }).store), false, 'unreadable: stays pending');
  const other = kept({ primary: false });
  assert.equal(await forgetStored(loss, other.store), false, 'the saved conversation is the primary window\'s');
  assert.equal(other.state.conversation.length, 1);
  const failing = kept();
  failing.store.setArchive = async () => false;
  assert.equal(await forgetStored(loss, failing.store), false);
});

test('the window takes the pending loss before it shows chats, and after it listens', () => {
  const ai = readFileSync(new URL('./ai.ts', import.meta.url), 'utf8');
  const load = ai.slice(ai.indexOf('async loadSaved()'), ai.indexOf('async moveLegacy()'));
  assert.ok(load.indexOf('await this.settleLoss()') > 0);
  assert.ok(load.indexOf('await this.settleLoss()') < load.indexOf('this.messages ='));
  assert.match(ai, /async loadHistory\(\) \{\n\s+await this\.ready\(\);/);
  const ent = readFileSync(new URL('./enterprise.ts', import.meta.url), 'utf8');
  assert.ok(ent.indexOf('await pendingLoss()') > ent.indexOf("'enterprise-narrowed', (e)"));
});

test('only ent- ids are the company', () => {
  assert.equal(isCompanyId('ent-p1'), true);
  assert.equal(isCompanyId('c1'), false);
  assert.equal(isCompanyId('entx'), false);
  assert.equal(isCompanyId(''), false);
  assert.equal(isCompanyId(null), false);
});

test('a chat that used a company connection goes, the others stay', () => {
  const company = { id: 'a', messages: [{}, { company: true }] };
  const normal = { id: 'b', messages: [{}, {}] };
  assert.equal(usedCompany(company.messages), true);
  assert.deepEqual(withoutCompanyChats([company, normal]).map((c) => c.id), ['b']);
  assert.deepEqual(withoutCompanyChats([]), []);
});

test('only what was lost goes: a database, a connection, never the rest', () => {
  const lost = {
    connections: ['ent-a'],
    databases: [
      { connection_id: 'ent-b', databases: ['d1'], keep: ['d2'] },
      { connection_id: 'ent-c', databases: [], keep: ['d3'] },
    ],
  };
  assert.equal(databaseLost(lost, 'ent-a', 'anything'), true);
  assert.equal(databaseLost(lost, 'ent-b', 'd1'), true);
  assert.equal(databaseLost(lost, 'ent-b', 'd2'), false);
  assert.equal(databaseLost(lost, 'ent-b', 'd9'), true, 'not in keep');
  assert.equal(databaseLost(lost, 'ent-b', ''), true, 'the default one can be it');
  assert.equal(databaseLost(lost, 'ent-c', 'd3'), false);
  assert.equal(databaseLost(lost, 'ent-c', 'd4'), true);
  assert.equal(databaseLost(lost, 'ent-z', 'd1'), false);
  assert.equal(databaseLost(lost, 'c1', 'd1'), false);
});

test('a chat goes only if it quoted what was lost', () => {
  const lost = { connections: ['ent-a'], databases: [{ connection_id: 'ent-b', databases: ['d1'], keep: ['d2'] }] };
  const chat = (id, ...messages) => ({ id, messages });
  const list = [
    chat('on-a', { company: true, companyConnection: 'ent-a', companyDatabase: 'x' }),
    chat('on-b-d1', { company: true, companyConnection: 'ent-b', companyDatabase: 'd1' }),
    chat('on-b-d2', { company: true, companyConnection: 'ent-b', companyDatabase: 'd2' }),
    chat('old-untagged', { company: true }),
    chat('normal', {}, {}),
  ];
  assert.equal(usedLost(list[2].messages, lost), false);
  assert.deepEqual(withoutLostChats(list, lost).map((c) => c.id), ['on-b-d2', 'normal']);
  assert.deepEqual(withoutLostChats([], lost), []);
});
