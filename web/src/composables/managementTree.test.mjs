// Tests for the explorer's "Administración" node (managementTree.ts): what
// it shows while reading, for a flat jobs list and for a managed scheduler,
// the system toggle and the job's icon state. Run:
// `node --test src/composables/managementTree.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';

const { buildManagement, jobState, systemCount } = await import('./managementTree.ts');

const t = (key, o) => (o?.count !== undefined ? `${key}:${o.count}` : key);
const tb = (s) => s;
const job = (id, over = {}) => ({
  id, name: `job ${id}`, kind: 'job', enabled: true, running: false, system: false, last_outcome: null,
  schedule: null, next_run: null, description: null, group: null, has_history: true, ...over,
});
const input = (over) => ({ connectionId: 'c1', entry: undefined, scheduler: undefined, showSystem: false, t, tb, ...over });
const entry = (jobs, over = {}) => ({ loading: false, error: null, at: 1, list: { jobs, notes: [] }, ...over });

test('nothing read yet shows only "loading", and a read in flight too', () => {
  assert.deepEqual(buildManagement(input()).children.map((c) => c.status), ['loading']);
  const reading = entry([], { loading: true, list: null });
  assert.deepEqual(buildManagement(input({ entry: reading })).children.map((c) => c.status), ['loading']);
});

test('a flat list shows each job, with its state, schedule and switched-off flag', () => {
  const n = buildManagement(input({
    entry: entry([
      job('a', { last_outcome: 'succeeded', schedule: 'Cada hora' }),
      job('b', { enabled: false, last_outcome: 'failed' }),
      job('c', { running: true }),
    ]),
  }));
  assert.equal(n.id, 'mg:c1');
  assert.deepEqual(n.children.map((c) => [c.type, c.jobState, c.off]), [['srvjob', 'done', false], ['srvjob', 'failed', true], ['srvjob', 'running', false]]);
  assert.equal(n.children[0].hint, 'Cada hora');
  assert.equal(n.children[1].hint, 'scheduled:server.disabled');
  assert.equal(n.children[2].hint, 'scheduled:server.onDemand');
});

test('no jobs says so, unless the engine gave notes (they explain why)', () => {
  assert.deepEqual(buildManagement(input({ entry: entry([]) })).children.map((c) => c.status), ['empty']);
  const withNote = buildManagement(input({ entry: entry([], { list: { jobs: [], notes: ['pg_cron está en otra base'] } }) }));
  assert.deepEqual(withNote.children.map((c) => [c.type, c.label]), [['srvnote', 'pg_cron está en otra base']]);
});

test('system jobs are hidden until the toggle shows them, and the toggle says how many', () => {
  const e = entry([job('a'), job('s1', { system: true }), job('s2', { system: true })]);
  const hidden = buildManagement(input({ entry: e }));
  assert.deepEqual(hidden.children.map((c) => c.type), ['srvjob', 'srvsystem']);
  assert.equal(hidden.children[1].label, 'scheduled:server.showSystem:2');
  const shown = buildManagement(input({ entry: e, showSystem: true }));
  assert.deepEqual(shown.children.map((c) => c.type), ['srvjob', 'srvjob', 'srvjob', 'srvsystem']);
  assert.equal(shown.children[3].label, 'scheduled:server.hideSystem:2');
  assert.equal(systemCount(e, undefined), 2);
});

const kind = (key, label) => ({ key, label, singular: label });
const sched = (kinds, items = {}, over = {}) => ({ info: { kinds, notes: [], logs: false }, error: null, at: 1, items, ...over });

test('a managed scheduler shows its kinds with the jobs first, the rest loading until opened', () => {
  const s = sched([kind('job', 'Jobs'), kind('schedule', 'Schedules')]);
  const n = buildManagement(input({ entry: entry([job('a')]), scheduler: s }));
  assert.deepEqual(n.children.map((c) => [c.type, c.schedKind.key, c.count]), [['srvkind', 'job', 1], ['srvkind', 'schedule', undefined]]);
  assert.deepEqual(n.children[0].children.map((c) => c.type), ['srvjob']);
  assert.deepEqual(n.children[1].children.map((c) => c.status), ['loading']);
});

test('a kind lists its objects once read, with system ones apart, and says when it has none', () => {
  const items = {
    schedule: { loading: false, error: null, list: { items: [
      { id: '1', name: 'Diario', enabled: true, system: false },
      { id: '2', name: 'Interno', enabled: true, system: true },
      { id: '3', name: 'Apagado', enabled: false, system: false },
    ], notes: [] } },
    operator: { loading: false, error: null, list: { items: [], notes: [] } },
  };
  const s = sched([kind('job', 'Jobs'), kind('schedule', 'Schedules'), kind('operator', 'Operators')], items);
  const n = buildManagement(input({ entry: entry([]), scheduler: s }));
  const schedules = n.children.find((c) => c.schedKind.key === 'schedule');
  assert.deepEqual(schedules.children.map((c) => [c.label, c.off]), [['Diario', false], ['Apagado', true]]);
  assert.equal(schedules.count, 2);
  assert.deepEqual(n.children.find((c) => c.schedKind.key === 'operator').children.map((c) => c.status), ['empty']);
  assert.equal(n.children.at(-1).type, 'srvsystem');
});

test('a failed read of a kind keeps the jobs and shows the error under the kind', () => {
  const s = sched([kind('job', 'Jobs'), kind('alert', 'Alerts')], { alert: { loading: false, error: 'permiso denegado', list: null } });
  const n = buildManagement(input({ entry: entry([job('a')]), scheduler: s }));
  assert.deepEqual(n.children[0].children.map((c) => c.type), ['srvjob']);
  assert.deepEqual(n.children[1].children.map((c) => [c.status, c.label]), [['error', 'permiso denegado']]);
});

test('the scheduler\'s log is the last row, and an error of the jobs read shows first', () => {
  const s = sched([kind('job', 'Jobs')], {}, { info: { kinds: [kind('job', 'Jobs')], notes: [], logs: true } });
  const n = buildManagement(input({ entry: entry([job('a')], { error: 'sin conexión' }), scheduler: s }));
  assert.equal(n.children[0].status, 'error');
  assert.equal(n.children.at(-1).type, 'srvlog');
});

test('job states: the outcome, or running while it runs', () => {
  assert.equal(jobState(job('a', { last_outcome: 'succeeded' })), 'done');
  assert.equal(jobState(job('a', { last_outcome: 'failed' })), 'failed');
  assert.equal(jobState(job('a', { last_outcome: 'retrying' })), 'running');
  assert.equal(jobState(job('a', { last_outcome: 'skipped' })), 'interrupted');
  assert.equal(jobState(job('a', { last_outcome: 'succeeded', running: true })), 'running');
  assert.equal(jobState(job('a')), 'none');
});
