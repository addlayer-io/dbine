// "Comparar configuración": normalized comparison, script changes, export.
// Run: `node --test src/composables/configCompare.test.mjs` from web/.
// Not part of the app's build.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { changesFor, compare, convert, display, normalized, toCsv, toHtml, unitFactor } from './configCompare.ts';

const s = (name, value, extra = {}) => ({ scope: 'server', name, value, ...extra });
const server = (settings, extensions = [], version = '16.4') => ({ version, edition: null, settings, extensions, notes: [] });

test('units', () => {
  assert.deepEqual(unitFactor('8kB'), { dim: 'B', factor: 8192 });
  assert.deepEqual(unitFactor('MB'), { dim: 'B', factor: 1024 ** 2 });
  assert.deepEqual(unitFactor('ms'), { dim: 'ms', factor: 1 });
  assert.deepEqual(unitFactor('min'), { dim: 'ms', factor: 60_000 });
  assert.deepEqual(unitFactor('MiB'), { dim: 'B', factor: 1024 ** 2 });
  assert.deepEqual(unitFactor('m'), { dim: 'ms', factor: 60_000 });
  assert.deepEqual(unitFactor('M'), { dim: 'B', factor: 1024 ** 2 });
  assert.equal(unitFactor('widgets'), null);
});

test('the same meaning normalizes the same', () => {
  // 4096 kB = 4MB written with its own suffix.
  assert.equal(normalized(s('work_mem', '4096', { unit: 'kB', kind: 'integer' })), normalized(s('work_mem', '4MB', { kind: 'string' })));
  // IEC suffixes with decimals (Neo4j's `512.00MiB`); Elasticsearch's minutes.
  assert.equal(normalized(s('heap', '512.00MiB')), normalized(s('heap', '536870912', { unit: 'B' })));
  assert.equal(normalized(s('ttl', '1m')), normalized(s('ttl', '60s')));
  // Block units.
  assert.equal(normalized(s('shared_buffers', '16384', { unit: '8kB' })), normalized(s('shared_buffers', '128', { unit: 'MB' })));
  assert.equal(normalized(s('fsync', 'on', { kind: 'bool' })), normalized(s('fsync', 'TRUE', { kind: 'bool' })));
  assert.equal(normalized(s('x', 'ON')), normalized(s('x', 'on')));
  assert.equal(normalized(s('lvl', 'Replica', { kind: 'enum' })), normalized(s('lvl', 'replica', { kind: 'enum' })));
  assert.equal(normalized(s('libs', 'a, b', { kind: 'list' })), normalized(s('libs', 'a,b', { kind: 'list' })));
  assert.notEqual(normalized(s('libs', 'a,b', { kind: 'list' })), normalized(s('libs', 'b,a', { kind: 'list' })));
  // -1 is a sentinel, never scaled.
  assert.equal(normalized(s('t', '-1', { unit: 'ms' })), normalized(s('t', '-1', { unit: 's' })));
  assert.notEqual(normalized(s('t', '1', { unit: 'ms' })), normalized(s('t', '1', { unit: 's' })));
  // Strings are exact.
  assert.notEqual(normalized(s('tz', 'UTC')), normalized(s('tz', 'utc')));
  // Secrets compare by hash.
  assert.equal(normalized(s('pw', null, { hash: 'ab' })), normalized(s('pw', null, { hash: 'ab' })));
  assert.notEqual(normalized(s('pw', null, { hash: 'ab' })), normalized(s('pw', null, { hash: 'cd' })));
});

test('display shows the engine value and the human size', () => {
  assert.equal(display(s('shared_buffers', '16384', { unit: '8kB' })), '16384 8kB (128 MB)');
  assert.equal(display(s('work_mem', '4', { unit: 'MB' })), '4 MB');
  assert.equal(display(s('pw', null, { hash: 'ab' })), '••••••');
  assert.equal(display(undefined), '');
});

test('compare classifies rows, extensions and versions', () => {
  const a = server([
    s('work_mem', '4096', { unit: 'kB', kind: 'integer' }),
    s('fsync', 'on', { kind: 'bool' }),
    s('only_a', '1'),
    s('port', '5432', { host_specific: true }),
    { scope: 'database', name: 'work_mem', value: '8MB' },
  ], [{ scope: 'database', name: 'vector', version: '0.8.0', kind: 'extension' }, { scope: 'database', name: 'hstore', version: '1.8', kind: 'extension' }]);
  const b = server([
    s('work_mem', '8192', { unit: 'kB', kind: 'integer' }),
    s('fsync', 'true', { kind: 'bool' }),
    s('only_b', '1'),
    s('port', '5433', { host_specific: true }),
  ], [{ scope: 'database', name: 'vector', version: '0.7.4', kind: 'extension' }, { scope: 'database', name: 'pg_trgm', version: '1.6', kind: 'extension' }], '16.6');
  const d = compare(a, b);
  const st = Object.fromEntries(d.settings.map((r) => [`${r.scope}.${r.name}`, r.status]));
  assert.deepEqual(st, {
    'server.fsync': 'same', 'server.only_a': 'onlyA', 'server.only_b': 'onlyB', 'server.port': 'changed',
    'server.work_mem': 'changed', 'database.work_mem': 'onlyA',
  });
  assert.equal(d.settings.at(-1).scope, 'database');
  assert.ok(d.settings.find((r) => r.name === 'port').hostSpecific);
  assert.deepEqual(d.counts, { same: 1, changed: 2, onlyA: 2, onlyB: 1 });
  assert.deepEqual(Object.fromEntries(d.extensions.map((r) => [r.name, r.status])), { hstore: 'onlyA', pg_trgm: 'onlyB', vector: 'changed' });
  assert.equal(d.version.same, false);
});

test('convert between units of a dimension', () => {
  assert.equal(convert('4', 'MB', 'kB'), '4096');
  assert.equal(convert('1000', 'kB', 'MB'), null);
  assert.equal(convert('16384', '8kB', '8kB'), '16384');
  assert.equal(convert('30', 's', 'ms'), '30000');
  assert.equal(convert('-1', 's', 'ms'), '-1');
  assert.equal(convert('on', null, null), 'on');
  assert.equal(convert('5', 'ms', 'kB'), null);
});

test('changes that make the target like the source', () => {
  const a = server([
    s('work_mem', '4', { unit: 'MB' }),
    s('shared_buffers', '16384', { unit: '8kB', restart: true }),
    s('server_version', '16.4', { read_only: true }),
    s('primary_conninfo', null, { hash: 'aa' }),
    s('only_a', '1'),
  ], [{ scope: 'database', name: 'vector', version: '0.8.0', kind: 'extension' }]);
  const b = server([
    s('work_mem', '8192', { unit: 'kB' }),
    s('shared_buffers', '32768', { unit: '8kB', restart: true }),
    s('server_version', '16.6', { read_only: true }),
    s('primary_conninfo', null, { hash: 'bb' }),
    s('only_b', 'x'),
  ], [
    { scope: 'database', name: 'vector', version: '0.7.4', kind: 'extension' },
    { scope: 'database', name: 'hstore', version: '1.8', kind: 'extension' },
  ]);
  const d = compare(a, b);
  const all = new Set(d.settings.map((r) => r.key));
  const exts = new Set(d.extensions.map((r) => r.key));
  const { changes, skipped } = changesFor(d, 'b', all, exts, 'ventas');
  assert.equal(changes.database, 'ventas');
  assert.deepEqual(changes.settings, [
    { scope: 'server', name: 'only_b', value: null, unit: null, restart: null },
    { scope: 'server', name: 'shared_buffers', value: '16384', unit: '8kB', restart: true },
    { scope: 'server', name: 'work_mem', value: '4096', unit: 'kB', restart: null },
  ]);
  assert.deepEqual(skipped.map((x) => `${x.name}:${x.why}`).sort(), ['only_a:missingOnTarget', 'primary_conninfo:sealed', 'server_version:readOnly']);
  assert.deepEqual(changes.extensions.map((e) => `${e.name}:${e.action}:${e.version}`), ['hstore:remove:null', 'vector:update:0.8.0']);
  // Only what's selected.
  const none = changesFor(d, 'b', new Set(), new Set(), null);
  assert.equal(none.changes.settings.length + none.changes.extensions.length, 0);
});

test('exports escape their cells', () => {
  const d = compare(server([s('a"b', 'x,y')]), server([s('a"b', '<z>')]));
  const labels = {
    title: 'Configuración', yes: 'sí', extensions: 'Extensiones', version: 'Versión',
    columns: { scope: 'Ámbito', name: 'Nombre', a: 'dev <1>', b: 'prod', status: 'Estado', default: 'Predeterminado', source: 'Origen', restart: 'Reinicio' },
    status: { same: 'igual', changed: 'distinto', onlyA: 'solo A', onlyB: 'solo B' },
    scope: (x) => x,
  };
  const csv = toCsv(d.settings, labels);
  // The sides' names head their columns.
  assert.match(csv, /^Ámbito,Nombre,dev <1>,prod,Estado,/);
  assert.match(csv, /"a""b","x,y",<z>,distinto/);
  const html = toHtml(d, d.settings, d.extensions, labels);
  assert.match(html, /<th>dev &lt;1&gt;<\/th><th>prod<\/th>/);
  assert.match(html, /&lt;z&gt;/);
  assert.doesNotMatch(html, /<z>|<1>/);
  // What a spreadsheet would run as a formula goes as text; numbers stay.
  const f = compare(server([s('f', '=HYPERLINK("x")'), s('n', '-1'), s('t', '@SUM(A1)')]), server([s('f', '+1+1'), s('n', '-1'), s('t', 'ok')]));
  const fcsv = toCsv(f.settings, labels);
  assert.match(fcsv, /,"'=HYPERLINK\(""x""\)",'\+1\+1,/);
  assert.match(fcsv, /,-1,-1,/);
  assert.match(fcsv, /,'@SUM\(A1\),ok,/);
});
