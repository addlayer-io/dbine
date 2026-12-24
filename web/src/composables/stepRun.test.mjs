// Tests for stepRun.ts. Run: `node --test src/composables/stepRun.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  Stepper, canAct, currentUnit, loadStepUnits, startStepping, stepAvailable, stepUnits,
} from './stepRun.ts';

const unit = (text, start, extra = {}) => ({ text, start, end: start + text.length, line: 1, kind: 'sql', repeat: 1, ...extra });
const lineOf = (doc) => (pos) => doc.slice(0, pos).split('\n').length;

/** Three statements, a stepper over them, and what each run gets. */
function setup(results = []) {
  const units = [0, 1, 2].map((i) => ({ text: `select ${i}`, from: i * 10, to: i * 10 + 8, line: i + 1, repeat: 1 }));
  const ran = [];
  const states = [];
  const answers = [...results];
  const stepper = new Stepper(startStepping(units, 'doc'), async (u) => {
    ran.push(u.text);
    return answers.shift() ?? { kind: 'ok' };
  }, (s) => states.push(s));
  return { stepper, ran, states };
}

test('next runs the current statement and stops at the following one', async () => {
  const { stepper, ran } = setup();
  assert.equal(currentUnit(stepper.state).text, 'select 0');
  await stepper.next();
  assert.deepEqual(ran, ['select 0']);
  assert.equal(stepper.state.status, 'ready');
  assert.equal(stepper.state.index, 1);
  assert.equal(currentUnit(stepper.state).text, 'select 1');
  await stepper.next();
  await stepper.next();
  assert.equal(stepper.state.status, 'done');
  assert.equal(stepper.state.executed, 3);
  assert.equal(currentUnit(stepper.state), null);
  // Nothing more to run.
  await stepper.next();
  assert.deepEqual(ran, ['select 0', 'select 1', 'select 2']);
});

test('the state reads "running" while a statement runs, and a second click does nothing', async () => {
  const units = [{ text: 'a', from: 0, to: 1, line: 1, repeat: 1 }, { text: 'b', from: 2, to: 3, line: 2, repeat: 1 }];
  let release;
  const ran = [];
  const stepper = new Stepper(startStepping(units, 'doc'), (u) => { ran.push(u.text); return new Promise((r) => { release = r; }); }, () => {});
  const first = stepper.next();
  assert.equal(stepper.state.status, 'running');
  assert.equal(canAct(stepper.state), false);
  await stepper.next();
  stepper.skip();
  assert.deepEqual(ran, ['a']);
  assert.equal(stepper.state.index, 0);
  release({ kind: 'ok' });
  await first;
  assert.equal(stepper.state.index, 1);
});

test('skip moves on without running; skipping the last one ends it', async () => {
  const { stepper, ran } = setup();
  stepper.skip();
  assert.equal(stepper.state.index, 1);
  assert.equal(stepper.state.skipped, 1);
  await stepper.next();
  stepper.skip();
  assert.deepEqual(ran, ['select 1']);
  assert.equal(stepper.state.status, 'done');
  assert.equal(stepper.state.executed, 1);
  assert.equal(stepper.state.skipped, 2);
});

test('run the rest goes to the end without stopping', async () => {
  const { stepper, ran } = setup();
  await stepper.next();
  await stepper.rest();
  assert.deepEqual(ran, ['select 0', 'select 1', 'select 2']);
  assert.equal(stepper.state.status, 'done');
  assert.equal(stepper.state.toEnd, false);
});

test('an error stops at its statement, also in run the rest; retry runs it again', async () => {
  const { stepper, ran } = setup([{ kind: 'ok' }, { kind: 'error', message: 'relation "x" does not exist' }]);
  await stepper.rest();
  assert.deepEqual(ran, ['select 0', 'select 1']);
  assert.equal(stepper.state.status, 'failed');
  assert.equal(stepper.state.index, 1);
  assert.equal(stepper.state.error, 'relation "x" does not exist');
  assert.equal(stepper.state.toEnd, false);
  // Retry: the same statement again (this time it works).
  await stepper.next();
  assert.deepEqual(ran, ['select 0', 'select 1', 'select 1']);
  assert.equal(stepper.state.status, 'ready');
  assert.equal(stepper.state.index, 2);
  assert.equal(stepper.state.error, null);
});

test('after an error, skip goes on and stop ends it', async () => {
  const a = setup([{ kind: 'error', message: 'boom' }]);
  await a.stepper.next();
  assert.equal(a.stepper.state.status, 'failed');
  a.stepper.skip();
  assert.equal(a.stepper.state.status, 'ready');
  assert.equal(a.stepper.state.index, 1);
  assert.equal(a.stepper.state.skipped, 1);

  const b = setup([{ kind: 'error', message: 'boom' }]);
  await b.stepper.next();
  b.stepper.stop();
  assert.equal(b.stepper.state.status, 'stopped');
  await b.stepper.next();
  assert.deepEqual(b.ran, ['select 0']);
});

test('a run that throws is a failure of that statement', async () => {
  const units = [{ text: 'a', from: 0, to: 1, line: 1, repeat: 1 }];
  const stepper = new Stepper(startStepping(units, 'doc'), async () => { throw new Error('connection lost'); }, () => {});
  await stepper.next();
  assert.equal(stepper.state.status, 'failed');
  assert.equal(stepper.state.error, 'connection lost');
});

test('a refused confirmation leaves the statement current, and stops run the rest', async () => {
  const { stepper, ran } = setup([{ kind: 'ok' }, { kind: 'declined' }]);
  await stepper.rest();
  assert.deepEqual(ran, ['select 0', 'select 1']);
  assert.equal(stepper.state.status, 'ready');
  assert.equal(stepper.state.index, 1);
  assert.equal(stepper.state.executed, 1);
  assert.equal(stepper.state.toEnd, false);
});

test('stop ends it; nothing more runs', async () => {
  const { stepper, ran } = setup();
  await stepper.next();
  stepper.stop();
  assert.equal(stepper.state.status, 'stopped');
  assert.equal(currentUnit(stepper.state), null);
  await stepper.next();
  await stepper.rest();
  stepper.skip();
  assert.deepEqual(ran, ['select 0']);
});

test('editing the text while stepping stops it; the same text changes nothing', async () => {
  const { stepper, ran, states } = setup();
  await stepper.next();
  const before = states.length;
  stepper.textChanged('doc');
  assert.equal(states.length, before, 'no new state for the same text');
  stepper.textChanged('doc edited');
  assert.equal(stepper.state.status, 'stopped');
  assert.equal(stepper.state.edited, true);
  await stepper.next();
  assert.deepEqual(ran, ['select 0']);
});

test('editing while a statement runs: it ends (its results kept) and nothing more runs', async () => {
  const units = [{ text: 'a', from: 0, to: 1, line: 1, repeat: 1 }, { text: 'b', from: 2, to: 3, line: 2, repeat: 1 }];
  let release;
  const ran = [];
  const stepper = new Stepper(startStepping(units, 'a;b'), (u) => { ran.push(u.text); return new Promise((r) => { release = r; }); }, () => {});
  const rest = stepper.rest();
  stepper.textChanged('a;b;c');
  release({ kind: 'ok' });
  await rest;
  assert.deepEqual(ran, ['a']);
  assert.equal(stepper.state.status, 'stopped');
  assert.equal(stepper.state.edited, true);
});

test('nothing to run: no stepping', () => {
  assert.equal(startStepping([], 'doc'), null);
});

// -- the same split as a whole run --------------------------------------------------------

test('it asks for the split a whole run goes through, not the statement-at-cursor one', async () => {
  const asked = [];
  const split = async (a) => { asked.push(a); return [unit('select 1', 0)]; };
  await loadStepUnits(split, 'select 1', 0, () => 1);
  assert.deepEqual(asked, [{ sql: 'select 1', statements: false }]);
});

test('SQL: the units run as the driver cut them, client commands left out, placed in the editor', async () => {
  // What MySQL's split gives for a DELIMITER script (offsets into the selection).
  const script = 'DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nCALL p();';
  const body = 'CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END';
  const units = [
    unit('DELIMITER //', 0, { kind: 'client_command' }),
    unit(body, script.indexOf(body), { line: 2 }),
    unit('DELIMITER ;', script.indexOf('DELIMITER ;'), { kind: 'client_command', line: 3 }),
    unit('CALL p()', script.indexOf('CALL p()'), { line: 4 }),
  ];
  const doc = `-- before\n${script}`;
  const base = doc.indexOf(script);
  const steps = await loadStepUnits(async () => units, script, base, lineOf(doc));
  assert.deepEqual(steps.map((s) => s.text), [body, 'CALL p()']);
  assert.equal(doc.slice(steps[0].from, steps[0].to), body);
  assert.equal(steps[0].line, 3);
  assert.equal(doc.slice(steps[1].from, steps[1].to), 'CALL p()');
  assert.equal(steps[1].line, 5);
});

test('T-SQL: a GO 3 batch runs whole, three times', () => {
  const steps = stepUnits([unit('SELECT 1; SELECT 2', 0, { kind: 'batch', repeat: 3 }), unit('SELECT 3', 24, { kind: 'batch', repeat: 1 })], 0, () => 1);
  assert.deepEqual(steps.map((s) => [s.text, s.repeat]), [['SELECT 1; SELECT 2', 3], ['SELECT 3', 1]]);
});

test('non-SQL (a MongoDB shell script): each command of the driver\'s split is a step', async () => {
  const script = 'use shop\ndb.orders.find({a: 1})\ndb.orders.countDocuments()';
  const units = ['use shop', 'db.orders.find({a: 1})', 'db.orders.countDocuments()']
    .map((t, i) => unit(t, script.indexOf(t), { line: i + 1 }));
  const steps = await loadStepUnits(async () => units, script, 0, lineOf(script));
  assert.deepEqual(steps.map((s) => [s.text, s.line]), [['use shop', 1], ['db.orders.find({a: 1})', 2], ['db.orders.countDocuments()', 3]]);
});

test('a unit the splitter rejects stops it before anything runs', async () => {
  const split = async () => [unit('SELECT 1', 0), unit('SELECT 2', 10, { error: 'GO: número de repeticiones inválido' })];
  await assert.rejects(loadStepUnits(split, 'x', 0, () => 1), /GO: número/);
});

test('engines that run a script in one request by nature have no stepping', () => {
  for (const id of ['snowflake', 'bigquery', 'influxdb']) assert.equal(stepAvailable(id), false, id);
  for (const id of ['postgres', 'mysql', 'sqlserver', 'oracle', 'mongodb', 'redis', 'neo4j', 'cassandra', 'influxdb1', 'influxdb3', 'elasticsearch']) {
    assert.equal(stepAvailable(id), true, id);
  }
  assert.equal(stepAvailable(''), false);
  assert.equal(stepAvailable(undefined), false);
});
