// Tests for InfluxDB's names in Flux completion
// (functionCompletion.fluxNameCompletion): buckets, measurements and fields
// inside the strings that name them.
// Run: `node --test src/composables/fluxCompletion.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { register } from 'node:module';

register('data:text/javascript,' + encodeURIComponent(`
export async function resolve(spec, ctx, next) {
  if (spec.startsWith('.') && !/\\.[cm]?[jt]s$/.test(spec)) return next(spec + '.ts', ctx);
  return next(spec, ctx);
}`));
const { EditorState } = await import('@codemirror/state');
const { CompletionContext } = await import('@codemirror/autocomplete');
const { fluxNameCompletion } = await import('./functionCompletion.ts');

const FIELDS = { cpu: ['usage_user', 'usage_system'], 'disk io': ['reads'] };
/** Each bucket's measurements and fields; `archive` isn't loaded yet. */
const BUCKETS = {
  telegraf: { measurements: ['cpu', 'mem', 'disk io'], fields: FIELDS },
  logs: { measurements: ['http'], fields: { http: ['status'] } },
};
const NAMES = {
  buckets: ['telegraf', 'my bucket'],
  bucket: 'telegraf',
  measurements: (b) => BUCKETS[b]?.measurements,
  fields: (b, m) => BUCKETS[b]?.fields[m],
};

/** `‸` marks the cursor. */
function at(text, names = NAMES) {
  const pos = text.indexOf('‸');
  assert.ok(pos >= 0, 'no cursor');
  const doc = text.slice(0, pos) + text.slice(pos + 1);
  return fluxNameCompletion(new CompletionContext(EditorState.create({ doc }), pos, false), names);
}
const labels = (r) => (r.result ? r.result.options.map((o) => o.label) : null);
const Q = 'from(bucket: "telegraf")\n  |> range(start: -1h)\n';

test('buckets in from(bucket: "…")', () => {
  assert.deepEqual(labels(at('from(bucket: "‸')), NAMES.buckets);
  assert.deepEqual(labels(at('from(bucket:"tel‸")')), NAMES.buckets);
  assert.equal(at('from(bucket: "tel‸').result.from, 14);
  assert.equal(at('from(bucket: "‸').kind, 'bucket');
  assert.ok(at('from(bucket: "‸').result.validFor.test('my b'));
});

test('measurements where _measurement is compared', () => {
  const telegraf = BUCKETS.telegraf.measurements;
  assert.deepEqual(labels(at(Q + '  |> filter(fn: (r) => r._measurement == "‸')), telegraf);
  assert.deepEqual(labels(at(Q + '  |> filter(fn: (r) => r["_measurement"] == "c‸")')), telegraf);
  assert.deepEqual(labels(at(Q + '  |> filter(fn: (r) => r._measurement != "‸')), telegraf);
  assert.equal(at(Q + '  |> filter(fn: (r) => r._measurement == "‸').kind, 'measurement');
});

test('fields of the query\'s measurement where _field is compared', () => {
  const q = Q + '  |> filter(fn: (r) => r._measurement == "cpu")\n';
  assert.deepEqual(labels(at(q + '  |> filter(fn: (r) => r._field == "‸')), FIELDS.cpu);
  assert.deepEqual(labels(at(Q + '  |> filter(fn: (r) => r._measurement == "cpu" and r["_field"] == "us‸")')), FIELDS.cpu);
  assert.deepEqual(labels(at(Q + '  |> filter(fn: (r) => r._measurement == "disk io" and r._field == "‸')), ['reads']);
});

test('a measurement whose fields aren\'t loaded asks for them', () => {
  const r = at(Q + '  |> filter(fn: (r) => r._measurement == "mem" and r._field == "‸');
  assert.deepEqual(r.result.options, []);
  assert.equal(r.needColumns, 'mem');
});

test('a quote in a name is escaped', () => {
  const r = at('from(bucket: "‸', { ...NAMES, buckets: ['say "hi"'] });
  assert.equal(r.result.options[0].apply, 'say \\"hi\\"');
  assert.equal(at('from(bucket: "‸').result.options[0].apply, undefined);
});

test('no names known yet: empty, the slot reached', () => {
  const r = at('from(bucket: "‸', { buckets: [], bucket: 'telegraf', measurements: () => [], fields: () => undefined });
  assert.deepEqual(r.result.options, []);
  assert.equal(r.needNames, true);
});

test('nothing elsewhere', () => {
  for (const text of [
    'from(bucket: ‸', '‸', 'x = "‸', Q + '  |> filter(fn: (r) => r.host == "‸', Q + '  |> filter(fn: (r) => r._field == "‸',
    '// from(bucket: "‸', 'from(bucket: "a") |> range(start: "‸',
  ]) {
    assert.equal(at(text).result, null, text);
  }
});

test('the measurements and fields of the bucket the query reads', () => {
  const logs = 'from(bucket: "logs")\n  |> range(start: -1h)\n';
  const r = at(logs + '  |> filter(fn: (r) => r._measurement == "‸');
  assert.deepEqual(labels(r), ['http']);
  assert.equal(r.bucket, 'logs');
  assert.deepEqual(labels(at(logs + '  |> filter(fn: (r) => r._measurement == "http" and r._field == "‸')), ['status']);
  // No from(): the tab's bucket.
  const tab = at('filter(fn: (r) => r._measurement == "‸');
  assert.deepEqual(labels(tab), BUCKETS.telegraf.measurements);
  assert.equal(tab.bucket, 'telegraf');
  // Two queries: the one the cursor is in.
  assert.deepEqual(labels(at(logs + '\n' + Q + '  |> filter(fn: (r) => r._measurement == "‸')), BUCKETS.telegraf.measurements);
});

test('a bucket not loaded yet is asked for', () => {
  const r = at('from(bucket: "archive")\n  |> filter(fn: (r) => r._measurement == "‸');
  assert.deepEqual(r.result.options, []);
  assert.equal(r.needDatabase, 'archive');
  assert.equal(r.needNames, undefined);
});

test('another bucket\'s measurement whose fields aren\'t loaded asks for them there', () => {
  const r = at('from(bucket: "logs")\n  |> filter(fn: (r) => r._measurement == "dns" and r._field == "‸');
  assert.deepEqual(r.result.options, []);
  assert.equal(r.needColumns, 'dns');
  assert.equal(r.bucket, 'logs');
});
