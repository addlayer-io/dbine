// Tests for the "On connect" tab of the connection form. Run:
// `node --test src/composables/onConnect.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const {
  appendSnippet, draftForVar, fieldOf, missingForVar, readOnConnect, validName, varFromDraft, variablesOf, writeOnConnect, TEXT_OPTION, VARS_OPTION,
} = await import('./onConnect.ts');
const { emptyDraft, orderedKinds, isExternal, SOURCES_OPTION } = await import('./secretSources.ts');

test('the variables of a text, once each, in order', () => {
  assert.deepEqual(variablesOf('SET a = ${B}; SET c = ${raw:A}; SET d = ${B}'), ['B', 'A']);
  assert.deepEqual(variablesOf('SET a = ${1A} ${A-B} ${} ${ok_1}'), ['ok_1']);
  assert.deepEqual(variablesOf('no variables'), []);
  assert.ok(validName('_A1'));
  assert.ok(!validName('A'.repeat(65)));
});

test('the text and each variable\'s source go to the options; values never in the text', () => {
  const options = {};
  const sources = {};
  const drafts = {
    TOKEN: emptyDraft('saved'),
    WHO: emptyDraft('ask'),
    HOME_DIR: { ...emptyDraft('env'), env_name: 'HOME' },
    PW: { ...emptyDraft('command'), command: 'pass show db' },
  };
  const text = "ATTACH 'quack:h:1' AS r (TOKEN ${TOKEN});\nSET a = ${WHO};\nSET b = ${HOME_DIR};\nSET c = ${PW};";
  writeOnConnect(options, sources, text, drafts, { TOKEN: 's3cret', WHO: 'ignored' });
  assert.equal(options[TEXT_OPTION], text);
  assert.deepEqual(JSON.parse(options[VARS_OPTION]), {
    TOKEN: { from: 'keychain' }, WHO: { from: 'ask' }, HOME_DIR: { from: 'env', name: 'HOME' }, PW: { from: 'source' },
  });
  // The typed value goes apart (the backend moves it to the keychain)…
  assert.equal(options[fieldOf('TOKEN')], 's3cret');
  // …and only for variables kept in the keychain.
  assert.equal(options[fieldOf('WHO')], undefined);
  assert.deepEqual(sources[fieldOf('PW')], { kind: 'command', command: 'pass show db' });
  assert.ok(!options[TEXT_OPTION].includes('s3cret'));
  assert.ok(!options[VARS_OPTION].includes('s3cret'));
});

test('an empty text writes nothing', () => {
  const options = {};
  writeOnConnect(options, {}, '   \n', {}, { A: 'x' });
  assert.deepEqual(options, {});
});

test('a saved setup reads back into the form\'s drafts', () => {
  const options = {
    [TEXT_OPTION]: 'SET a = ${A}; SET b = ${B}; SET c = ${C}; SET d = ${D}',
    [VARS_OPTION]: JSON.stringify({ B: { from: 'ask' }, C: { from: 'env', name: 'PGUSER' }, D: { from: 'source' } }),
    [SOURCES_OPTION]: JSON.stringify({ 'on_connect.D': { kind: 'command', command: 'x' } }),
  };
  const { text, vars } = readOnConnect(options);
  assert.equal(text, options[TEXT_OPTION]);
  assert.equal(draftForVar(vars.A, undefined).kind, 'saved');
  assert.equal(draftForVar(vars.B, undefined).kind, 'ask');
  const c = draftForVar(vars.C, undefined);
  assert.equal(c.kind, 'env');
  assert.equal(c.env_name, 'PGUSER');
  const d = draftForVar(vars.D, { kind: 'command', command: 'x' });
  assert.equal(d.kind, 'command');
  assert.equal(d.command, 'x');
  assert.deepEqual(varFromDraft(d), { from: 'source' });
  assert.deepEqual(readOnConnect({ [VARS_OPTION]: 'not json' }).vars, {});
  assert.deepEqual(readOnConnect(undefined), { text: '', vars: {} });
});

test('what a variable\'s source still needs', () => {
  assert.deepEqual(missingForVar({ ...emptyDraft('env'), env_name: '' }), ['env_name']);
  assert.deepEqual(missingForVar({ ...emptyDraft('env'), env_name: 'BAD NAME' }), ['env_name']);
  assert.deepEqual(missingForVar({ ...emptyDraft('env'), env_name: 'PGUSER' }), []);
  assert.deepEqual(missingForVar(emptyDraft('saved')), []);
  assert.deepEqual(missingForVar(emptyDraft('command')), ['command']);
});

test('environment variables are offered only where asked for, and are not a manager', () => {
  const label = (k) => k;
  assert.ok(!orderedKinds(label, 'es', true).local.includes('env'));
  assert.deepEqual(orderedKinds(label, 'es', true, true).local, ['saved', 'ask', 'env', 'command']);
  assert.ok(!isExternal(emptyDraft('env')));
});

test('a template is added on a line of its own', () => {
  assert.equal(appendSnippet('', 'LOAD x;\n'), 'LOAD x;\n');
  assert.equal(appendSnippet('SET a = 1;\n\n', 'LOAD x;\n'), 'SET a = 1;\nLOAD x;\n');
});
