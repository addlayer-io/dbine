// Tests for the formatter's profiles (formatProfiles.ts): cleaning what is
// stored or imported, JSON export and import, which profile applies, names
// and the per-connection choice. Run:
// `node --test src/composables/formatProfiles.test.mjs` from web/ (Node 23.6+
// strips the TypeScript types itself). Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

// formatProfiles.ts imports its siblings without an extension (as Vite does):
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
const {
  DEFAULT_PROFILE,
  FORMAT_ACTIVE_SETTING,
  FORMAT_BY_CONNECTION_SETTING,
  FORMAT_ON_PASTE_SETTING,
  FORMAT_PROFILES_SETTING,
  exportProfiles,
  NUMBER_FIELDS,
  PROFILE_LIMITS,
  freeName,
  mergeProfiles,
  normalizeProfile,
  parseProfiles,
  profileNameError,
  resolveProfile,
  withConnectionProfile,
  withUniqueNames,
} = await import('./formatProfiles.ts');

test('a stored or imported profile is cleaned: bad values take the default, numbers are clamped', () => {
  const p = normalizeProfile(
    {
      name: '  Equipo  ',
      keywordCase: 'UPPER',
      tabWidth: 99,
      expressionWidth: 0,
      linesBetweenQueries: -3,
      useTabs: 'yes',
      indentStyle: 'tabularLeft',
      denseOperators: true,
      extra: 1,
    },
    'x1',
  );
  assert.deepEqual(p, {
    ...DEFAULT_PROFILE,
    id: 'x1',
    name: 'Equipo',
    tabWidth: 8,
    expressionWidth: 20,
    linesBetweenQueries: 0,
    indentStyle: 'tabularLeft',
    denseOperators: true,
  });
  assert.equal(normalizeProfile({ ...DEFAULT_PROFILE, tabWidth: 3.6, name: 'R' }, 'x').tabWidth, 4);
  assert.equal(normalizeProfile({ ...DEFAULT_PROFILE, expressionWidth: 'wide', name: 'R' }, 'x').expressionWidth, 50);
  assert.equal(normalizeProfile({ keywordCase: 'upper' }, 'x2'), null); // no name
  assert.equal(normalizeProfile({ name: '   ' }, 'x2'), null);
  assert.equal(normalizeProfile('nope', 'x3'), null);
  assert.equal(normalizeProfile({ name: 'x'.repeat(80) }, 'x4').name.length, 60);
});

const omitId = ({ id: _id, ...rest }) => rest;

test('the settings keys travel with sync', () => {
  for (const k of [FORMAT_PROFILES_SETTING, FORMAT_ACTIVE_SETTING, FORMAT_BY_CONNECTION_SETTING, FORMAT_ON_PASTE_SETTING]) {
    assert.ok(!k.startsWith('local.'), k);
  }
});

test('export then import gives the same profiles; a name already used is replaced in place and keeps its id', () => {
  const team = { ...DEFAULT_PROFILE, id: 'p1', name: 'Equipo', keywordCase: 'upper', tabWidth: 4 };
  const json = exportProfiles([team]);
  assert.deepEqual(JSON.parse(json), { dbine: 'format-profiles', version: 1, profiles: [omitId(team)] });
  const back = parseProfiles(json);
  assert.deepEqual(back, [omitId(team)]);
  const mine = { ...DEFAULT_PROFILE, id: 'm1', name: 'equipo ', tabWidth: 2 };
  const other = { ...DEFAULT_PROFILE, id: 'm2', name: 'Otro' };
  const r = mergeProfiles([mine, other], [...back, { ...back[0], name: 'Nuevo' }], () => 'n1');
  assert.equal(r.added, 1);
  assert.equal(r.replaced, 1);
  assert.deepEqual(
    r.profiles.map((p) => [p.id, p.name, p.tabWidth]),
    [['m1', 'Equipo', 4], ['m2', 'Otro', 2], ['n1', 'Nuevo', 4]],
  );
});

test('import rejects what is not a profiles file and cleans what it reads', () => {
  for (const bad of [
    '',
    'nope',
    '[]',
    '{"profiles": 3}',
    '{"dbine":"x","profiles":[]}',
    JSON.stringify({ dbine: 'format-profiles', profiles: Array(101).fill({ name: 'a' }) }),
  ]) {
    assert.throws(() => parseProfiles(bad), /format:import\.invalid/, bad.slice(0, 30));
  }
  const got = parseProfiles(
    JSON.stringify({
      dbine: 'format-profiles',
      version: 1,
      profiles: [{ name: 'A', expressionWidth: 0, keywordCase: 'shout' }, { keywordCase: 'upper' }, 'x', { name: 'B' }, { name: 'b', tabWidth: 3 }],
    }),
  );
  // Nothing that is a profile is lost: a nameless one gets the default name,
  // a repeated name a free one (texts come back as their keys here).
  assert.deepEqual(got, [
    { ...omitId(DEFAULT_PROFILE), name: 'A', expressionWidth: 20 },
    { ...omitId(DEFAULT_PROFILE), name: 'format:newName', keywordCase: 'upper' },
    { ...omitId(DEFAULT_PROFILE), name: 'B' },
    { ...omitId(DEFAULT_PROFILE), name: 'b (2)', tabWidth: 3 },
  ]);
  // Those new names are free among the user's profiles too, so they never
  // replace one of them; a name the file gives on purpose still does.
  const mine = [{ ...DEFAULT_PROFILE, id: 'm1', name: 'format:newName' }, { ...DEFAULT_PROFILE, id: 'm2', name: 'B (2)' }, { ...DEFAULT_PROFILE, id: 'm3', name: 'b' }];
  const named = parseProfiles(
    JSON.stringify({ dbine: 'format-profiles', profiles: [{ keywordCase: 'upper' }, { name: 'B' }, { name: 'b', tabWidth: 3 }, { name: '  ' }] }),
    mine,
  ).map((p) => p.name);
  assert.deepEqual(named, ['format:newName (2)', 'B', 'b (3)', 'format:newName (3)']);
});

test('saved names are never empty or repeated: the default name, or a free one', () => {
  const list = [
    { ...DEFAULT_PROFILE, id: 'a', name: 'Equipo' },
    { ...DEFAULT_PROFILE, id: 'b', name: ' equipo ' },
    { ...DEFAULT_PROFILE, id: 'c', name: '   ' },
    { ...DEFAULT_PROFILE, id: 'd', name: 'Equipo (2)' },
  ];
  const fixed = withUniqueNames(list, 'Nuevo perfil');
  assert.deepEqual(fixed.map((p) => [p.id, p.name]), [['a', 'Equipo'], ['b', 'equipo (3)'], ['c', 'Nuevo perfil'], ['d', 'Equipo (2)']]);
  assert.equal(list[1].name, ' equipo '); // a copy: the form keeps what was typed
  // Every profile is kept, whatever its name.
  assert.equal(withUniqueNames([{ ...DEFAULT_PROFILE, id: 'x', name: '' }, { ...DEFAULT_PROFILE, id: 'y', name: '' }], 'P').length, 2);
});

test("the settings' number fields never round a value a profile can hold (an imported 47 stays 47)", () => {
  for (const [key, field] of Object.entries(NUMBER_FIELDS)) {
    assert.deepEqual([field.min, field.max], [...PROFILE_LIMITS[key]], key);
    assert.ok(!field.stepStrictly, `${key} must not snap to its step`);
  }
  assert.equal(normalizeProfile({ name: 'Importado', expressionWidth: 47 }, 'i').expressionWidth, 47);
});

test("a connection's profile, else the active one, else the built-in default", () => {
  const a = { ...DEFAULT_PROFILE, id: 'a', name: 'A' };
  const b = { ...DEFAULT_PROFILE, id: 'b', name: 'B' };
  assert.equal(resolveProfile([a, b], 'a', { c1: 'b' }, 'c1').id, 'b');
  assert.equal(resolveProfile([a, b], 'a', { c1: 'gone' }, 'c1').id, 'a'); // its profile was deleted
  assert.equal(resolveProfile([a, b], 'gone', {}, 'c1').id, 'default'); // the active one was deleted
  assert.equal(resolveProfile([a], 'a', { c1: 'default' }, 'c1').id, 'default'); // the built-in, chosen explicitly
  assert.equal(resolveProfile([a], 'a', {}, null).id, 'a');
  assert.equal(resolveProfile([], 'default', {}, 'c1'), DEFAULT_PROFILE);
});

test('profile names: required, unique ignoring case, and copies get a free name', () => {
  const list = [{ ...DEFAULT_PROFILE, id: 'a', name: 'Equipo' }, { ...DEFAULT_PROFILE, id: 'b', name: 'Equipo (2)' }];
  assert.equal(profileNameError(list, '  ', 'c'), 'empty');
  assert.equal(profileNameError(list, ' equipo ', 'c'), 'taken');
  assert.equal(profileNameError(list, 'Equipo', 'a'), null); // itself
  assert.equal(freeName('Equipo', list), 'Equipo (3)');
  assert.equal(freeName('Nuevo', list), 'Nuevo');
});

test('the per-connection choice: set, change, back to the general one, without touching the old map', () => {
  const m1 = withConnectionProfile({}, 'c1', 'b');
  assert.deepEqual(m1, { c1: 'b' });
  const m2 = withConnectionProfile(m1, 'c2', 'default');
  assert.deepEqual(m2, { c1: 'b', c2: 'default' });
  assert.deepEqual(withConnectionProfile(m2, 'c1', null), { c2: 'default' });
  assert.deepEqual(withConnectionProfile(m2, 'c1', ''), { c2: 'default' });
  assert.deepEqual(m1, { c1: 'b' });
});
