// Tests for the formatter's profiles (formatProfiles.ts): cleaning what is
// stored or imported. Run: `node --test src/composables/formatProfiles.test.mjs`
// from web/ (Node 23.6+ strips the TypeScript types itself). Not part of the
// app's build.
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
const { DEFAULT_PROFILE, normalizeProfile } = await import('./formatProfiles.ts');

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
