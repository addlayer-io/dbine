// Tests for the sides of "Comparar esquemas". Run: `node --test
// src/composables/compareSides.test.mjs` from web/. Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  aiRefusedForFiles, canSync, projectPath, reportFormat, sideReady, sideScope, sideSpec, snapshotFileName, sourceOfStep, stepSource, syncScriptActions, writable,
} from './compareSides.ts';

test('sideSpec builds the backend side', () => {
  assert.deepEqual(sideSpec({ type: 'live' }, 'c1', 'ventas'), { type: 'live', connection_id: 'c1', database: 'ventas', schemas: [] });
  assert.deepEqual(sideSpec(undefined, 'c1', 'ventas'), { type: 'live', connection_id: 'c1', database: 'ventas', schemas: [] });
  assert.deepEqual(sideSpec({ type: 'git', projectId: 'p', rev: '', path: 'db/model.dbine-schema.json' }, '', ''),
    { type: 'git', project_id: 'p', rev: 'HEAD', path: 'db/model.dbine-schema.json' });
  assert.deepEqual(sideSpec({ type: 'git', projectId: 'p', rev: ' v1 ', path: 'a.dbine-schema.json' }, '', ''),
    { type: 'git', project_id: 'p', rev: 'v1', path: 'a.dbine-schema.json' });
  assert.deepEqual(sideSpec({ type: 'snapshot', path: '/x/a.dbine-schema.json' }, 'c1', 'v'), { type: 'snapshot', path: '/x/a.dbine-schema.json' });
  assert.deepEqual(sideSpec({ type: 'folder', path: '/x/db' }, 'c1', 'v'), { type: 'folder', path: '/x/db' });
});

test('only live sides take changes', () => {
  assert.equal(writable({ type: 'live' }), true);
  assert.equal(writable(undefined), true);
  for (const s of [{ type: 'snapshot', path: 'a' }, { type: 'folder', path: 'b' }, { type: 'git', projectId: 'p', rev: 'HEAD', path: 'c' }]) {
    assert.equal(writable(s), false);
  }
  assert.equal(canSync({ type: 'live' }, { type: 'snapshot', path: 'a' }), true);
  assert.equal(canSync({ type: 'folder', path: 'a' }, { type: 'git', projectId: 'p', rev: '', path: 'c' }), false);
});

test('a side is ready when it names what it reads', () => {
  assert.equal(sideReady({ type: 'live' }, ''), false);
  assert.equal(sideReady({ type: 'live' }, 'c1'), true);
  assert.equal(sideReady({ type: 'snapshot', path: '' }, ''), false);
  assert.equal(sideReady({ type: 'folder', path: '/f' }, ''), true);
  assert.equal(sideReady({ type: 'git', projectId: 'p', rev: '', path: 'a.dbine-schema.json' }, ''), true);
  assert.equal(sideReady({ type: 'git', projectId: '', rev: 'HEAD', path: 'a.dbine-schema.json' }, ''), false);
});

test('a picked file becomes a project path', () => {
  assert.equal(projectPath('/p/repo', '/p/repo/db/model.dbine-schema.json'), 'db/model.dbine-schema.json');
  assert.equal(projectPath('/p/repo/', '/p/repo/s.dbine-schema.json'), 's.dbine-schema.json');
  assert.equal(projectPath('/p/repo', '/p/repo2/x.dbine-schema.json'), null);
  assert.equal(projectPath('C:\\p\\repo', 'C:\\p\\repo\\db\\s.dbine-schema.json'), 'db/s.dbine-schema.json');
  assert.equal(projectPath('C:\\p\\repo', 'c:\\P\\Repo\\s.dbine-schema.json'), 's.dbine-schema.json');
  assert.equal(projectPath('/p/repo', '/p/repo/../x.dbine-schema.json'), null);
  assert.equal(projectPath('/p/repo', '/p/repo'), null);
});

test('report format, scope and file name', () => {
  assert.equal(reportFormat('/t/r.md'), 'markdown');
  assert.equal(reportFormat('/t/r.Markdown'), 'markdown');
  assert.equal(reportFormat('/t/r.HTML'), 'html');
  assert.equal(reportFormat('/t/r'), 'html');
  assert.equal(sideScope(''), null);
  assert.deepEqual(sideScope('ventas'), { schemas: ['ventas'], kinds: 'all', objects: 'all' });
  assert.equal(snapshotFileName('ventas/2026'), 'ventas_2026.dbine-schema.json');
  assert.equal(snapshotFileName(''), 'esquema.dbine-schema.json');
  assert.equal(snapshotFileName('..'), 'esquema.dbine-schema.json');
});

test('a step source keeps the old shape when live', () => {
  const live = { connection_id: 'a', database: 'main', schemas: [] };
  assert.deepEqual(stepSource({ type: 'live' }, live), live);
  assert.deepEqual(stepSource({ type: 'git', projectId: 'p', rev: '', path: 'x.dbine-schema.json' }, live), { type: 'git', project_id: 'p', rev: 'HEAD', path: 'x.dbine-schema.json' });
  assert.deepEqual(stepSource({ type: 'snapshot', path: '/s/{date}.dbine-schema.json' }, live), { type: 'snapshot', path: '/s/{date}.dbine-schema.json' });
  assert.deepEqual(sourceOfStep(live), { type: 'live' });
  assert.deepEqual(sourceOfStep({ type: 'live', connection_id: 'a' }), { type: 'live' });
  assert.deepEqual(sourceOfStep({ type: 'folder', path: '/f' }), { type: 'folder', path: '/f' });
  assert.deepEqual(sourceOfStep({ type: 'git', project_id: 'p', rev: 'v1', path: 'x' }), { type: 'git', projectId: 'p', rev: 'v1', path: 'x' });
  assert.deepEqual(sourceOfStep(undefined), { type: 'live' });
});

test('a file side follows the company\'s AI rule, whatever the file says', () => {
  const forbids = { signedIn: true, allowsAi: false };
  const allows = { signedIn: true, allowsAi: true };
  const signedOut = { signedIn: false, allowsAi: false };
  // The failing input: a company snapshot with its mark removed, a personal live side.
  assert.equal(aiRefusedForFiles(false, true, forbids), true);
  assert.equal(aiRefusedForFiles(false, true, allows), false);
  assert.equal(aiRefusedForFiles(false, true, signedOut), false);
  assert.equal(aiRefusedForFiles(true, true, signedOut), true, 'marked: refused without a profile that allows it');
  assert.equal(aiRefusedForFiles(true, true, allows), false);
  assert.equal(aiRefusedForFiles(false, false, forbids), false, 'live sides: their own rule');
});

test('a file side\'s sync script can be copied but not opened as a query while the AI rule applies', () => {
  // The failing input: a company snapshot on one side, a signed-in profile that forbids the AI.
  const refused = aiRefusedForFiles(false, true, { signedIn: true, allowsAi: false });
  assert.deepEqual(syncScriptActions(refused), { copy: true, openAsQuery: false, ai: false });
  assert.deepEqual(syncScriptActions(false), { copy: true, openAsQuery: true, ai: true });
});
