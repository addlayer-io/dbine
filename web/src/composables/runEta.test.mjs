// Tests for runEta.ts (#231). Run: `node --test src/composables/runEta.test.mjs` from web/.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  against, estimateLabel, estimateTip, jobEstimate, localTime, median, RECENT_RUNS, runningAgainst, runningEta, runningLabel, runningSince,
  runningTip, summarize, taskEstimate, taskRunMs,
} from './runEta.ts';

/** A translator that shows the key and its values: `key{a=1,b=2}`. */
const t = (key, opts = {}) => `${key}{${Object.entries(opts).map(([k, v]) => `${k}=${v}`).join(',')}}`;
/** Durations as plain milliseconds, so the tests read the numbers. */
const ms = (n) => `${n}ms`;

const stmt = (ms, source = 'history', runs = 5, engine_source = null) => ({ start: 0, end: 1, line: 1, ms, source: ms == null ? null : source, runs, engine_source });
const est = (statements, unknown = statements.filter((s) => s.ms == null).length) => ({
  statements,
  total_ms: statements.some((s) => s.ms != null) ? statements.reduce((n, s) => n + (s.ms ?? 0), 0) : null,
  unknown,
});

test('median: odd, even, empty and junk', () => {
  assert.equal(median([5, 1, 3]), 3);
  assert.equal(median([4, 1, 3, 2]), 2.5);
  assert.equal(median([]), null);
  assert.equal(median([NaN, -1, 7]), 7);
});

test('against: fraction, past the estimate, never a negative remaining time', () => {
  assert.deepEqual(against(30_000, 120_000), { fraction: 0.25, over: false, remainingMs: 90_000 });
  assert.deepEqual(against(150_000, 120_000), { fraction: 1, over: true, remainingMs: 0 });
  assert.deepEqual(against(-5, 100), { fraction: 0, over: false, remainingMs: 100 });
  assert.equal(against(1000, null), null);
  assert.equal(against(1000, 0), null);
});

test('one statement from its own history', () => {
  const s = summarize(est([stmt(130_000, 'history', 7)]));
  assert.equal(s.totalMs, 130_000);
  assert.equal(estimateLabel(s, t, ms), 'query:eta.approx{duration=130000ms}');
  assert.deepEqual(estimateTip(s, t), ['query:eta.tip.history{count=7}']);
});

test('a similar statement says so, in the label and the tooltip', () => {
  const s = summarize(est([stmt(120_000, 'similar', 3)]));
  assert.equal(estimateLabel(s, t, ms), 'query:eta.approxSimilar{duration=120000ms}');
  assert.deepEqual(estimateTip(s, t), ['query:eta.tip.similar{count=3}']);
});

test("the engine's statistics name their source; a plan's estimate has no runs", () => {
  const stats = summarize(est([stmt(2_000, 'engine', 40, 'pg_stat_statements')]));
  assert.equal(estimateLabel(stats, t, ms), 'query:eta.approx{duration=2000ms}');
  assert.deepEqual(estimateTip(stats, t), ['query:eta.tip.engine{count=40,source=pg_stat_statements}']);
  const plan = summarize(est([stmt(9_000, 'engine', 0, 'plan')]));
  assert.deepEqual(estimateTip(plan, t), ['query:eta.tip.enginePlan{source=plan}']);
});

test('a script: the sum of the known statements, by source, with a note for the unknown', () => {
  const e = est([stmt(1_000, 'history', 4), stmt(null), stmt(2_000, 'similar', 2), stmt(500, 'engine', 9, 'v$sql'), stmt(null)]);
  const s = summarize(e);
  assert.equal(s.totalMs, 3_500);
  assert.equal(s.unknown, 2);
  assert.equal(estimateLabel(s, t, ms), 'query:eta.approxMoreSimilar{duration=3500ms}');
  assert.deepEqual(estimateTip(s, t), [
    'query:eta.tip.script{}',
    'query:eta.tip.scriptHistory{count=1}',
    'query:eta.tip.scriptSimilar{count=1}',
    'query:eta.tip.scriptEngine{count=1,sources=v$sql}',
    'query:eta.tip.unknown{count=2}',
  ]);
  // Without similar ones: "o más" alone.
  const plain = summarize(est([stmt(1_000), stmt(null)]));
  assert.equal(estimateLabel(plain, t, ms), 'query:eta.approxMore{duration=1000ms}');
});

test('nothing to show: no estimate, or no statement with one', () => {
  assert.equal(summarize(null), null);
  assert.equal(summarize(est([])), null);
  assert.equal(summarize(est([stmt(null), stmt(null)])), null);
});

test('while running: elapsed against the estimate, then past it', () => {
  const e = est([stmt(120_000)]);
  const at30 = runningEta(30_000, e, null);
  assert.equal(at30.kind, 'estimate');
  assert.equal(at30.fraction, 0.25);
  assert.equal(runningLabel(at30, '00:00:30', t, ms), 'query:eta.running.estimate{elapsed=00:00:30,estimate=query:eta.approx{duration=120000ms}}');
  assert.equal(runningTip(at30, t, ms)[0], 'query:eta.runTip.left{remaining=90000ms}');

  const past = runningEta(200_000, e, null);
  assert.equal(past.kind, 'estimate');
  assert.equal(past.over, true);
  assert.equal(past.fraction, 1);
  assert.equal(past.remainingMs, 0);
  assert.equal(runningLabel(past, '00:03:20', t, ms), 'query:eta.running.over{elapsed=00:03:20,estimate=query:eta.approx{duration=120000ms}}');
  assert.equal(runningTip(past, t, ms)[0], 'query:eta.runTip.over{estimate=query:eta.approx{duration=120000ms}}');
  // No negative remaining time anywhere.
  assert.ok(!runningTip(past, t, ms).some((l) => l.includes('-')));
});

test("while running: the engine's numbers win, and null goes back to the estimate", () => {
  const e = est([stmt(120_000), stmt(60_000)]);
  const progress = { percent: 42.7, remaining_ms: 50_000, phase: 'building index: scanning table', source: 'pg_stat_progress_create_index' };
  const engine = runningEta(30_000, e, { statement: 0, progress });
  assert.equal(engine.kind, 'engine');
  assert.ok(Math.abs(engine.fraction - 0.427) < 1e-9);
  assert.equal(engine.remainingMs, 50_000);
  assert.equal(runningLabel(engine, '00:00:30', t, ms), 'query:eta.running.percentRemaining{elapsed=00:00:30,percent=42,remaining=50000ms}');
  assert.deepEqual(runningTip(engine, t, ms), [
    'query:eta.runTip.enginePhase{source=pg_stat_progress_create_index,phase=building index: scanning table}',
    'query:eta.runTip.statement{n=1,total=2}',
    'query:eta.runTip.left{remaining=50000ms}',
  ]);

  // Only a percent; only a remaining time (the bar from elapsed and remaining).
  const pct = runningEta(30_000, e, { statement: 1, progress: { percent: 120, remaining_ms: null, phase: null, source: 'v$session_longops' } });
  assert.equal(pct.fraction, 1);
  assert.equal(runningLabel(pct, 'c', t, ms), 'query:eta.running.percent{elapsed=c,percent=100}');
  assert.deepEqual(runningTip(pct, t, ms), ['query:eta.runTip.engine{source=v$session_longops}', 'query:eta.runTip.statement{n=2,total=2}']);
  const left = runningEta(30_000, null, { statement: 0, progress: { percent: null, remaining_ms: 90_000, phase: null, source: 'sys.dm_exec_requests' } });
  assert.equal(left.fraction, 0.25);
  assert.equal(runningLabel(left, 'c', t, ms), 'query:eta.running.remaining{elapsed=c,remaining=90000ms}');

  // `progress: null`, or a report with neither number: the estimate again.
  assert.equal(runningEta(30_000, e, { statement: 0, progress: null }).kind, 'estimate');
  assert.equal(runningEta(30_000, e, { statement: 0, progress: { percent: null, remaining_ms: null, phase: 'x', source: 's' } }).kind, 'estimate');
  // Neither an estimate nor the engine: the clock alone.
  const none = runningEta(30_000, null, null);
  assert.equal(none.kind, 'none');
  assert.equal(runningLabel(none, '00:00:30', t, ms), '00:00:30');
  assert.deepEqual(runningTip(none, t, ms), []);
});

const run = (outcome, started, duration_ms) => ({ id: null, started, duration_ms, outcome, trigger: null, message: null, steps: [] });

test('a job: the median of its last successful runs, newest first, at most RECENT_RUNS', () => {
  const runs = [
    run('succeeded', '2026-11-30T03:00:00Z', 10_000),
    run('failed', '2026-11-29T03:00:00Z', 999_000),
    run('succeeded', '2026-11-28T03:00:00Z', 30_000),
    run('running', '2026-12-01T03:00:00Z', null),
    run('succeeded', '2026-11-27T03:00:00Z', 20_000),
  ];
  assert.deepEqual(jobEstimate(runs), { ms: 20_000, runs: 3 });
  assert.equal(jobEstimate([run('failed', null, 5)]), null);
  // 30 runs: only the newest 20 count (the old ones were much slower).
  const many = Array.from({ length: 30 }, (_, i) => run('succeeded', new Date(Date.UTC(2026, 10, 30 - i)).toISOString(), i < RECENT_RUNS ? 1_000 : 100_000));
  assert.deepEqual(jobEstimate(many.reverse()), { ms: 1_000, runs: RECENT_RUNS });
});

test("a running job's start: its running run, else a last start that can only be the current one", () => {
  const job = (last_outcome, last_started) => ({ running: true, last_outcome, last_started });
  const runs = [run('running', '2026-12-01T03:00:00Z', null), run('succeeded', '2026-11-30T03:00:00Z', 10)];
  assert.equal(runningSince(job('succeeded', '2026-11-30T03:00:00Z'), runs), '2026-12-01T03:00:00Z');
  // First run ever: the last start is the current run's.
  assert.equal(runningSince(job('running', '2026-12-01T03:00:00Z'), []), '2026-12-01T03:00:00Z');
  // The last start is a finished run's (SQL Server's way): unknown.
  assert.equal(runningSince(job('succeeded', '2026-11-30T03:00:00Z'), [runs[1]]), null);
  assert.equal(runningSince(job('succeeded', '2026-11-30T03:00:00Z'), []), null);
  // Newer than every finished run (Databricks' way): the current one.
  assert.equal(runningSince(job('succeeded', '2026-12-01T04:00:00Z'), [runs[1]]), '2026-12-01T04:00:00Z');
  assert.equal(runningSince({ running: false, last_outcome: 'running', last_started: 'x' }, runs), null);
});

const taskRun = (status, started_at, finished_at) => ({ id: started_at, task_id: 't', trigger: 'schedule', status, started_at, finished_at, steps: [], error: null });

test("a task run's times are the computer's local time", () => {
  assert.equal(localTime('2026-12-01 10:33:05'), new Date(2026, 11, 1, 10, 33, 5).getTime());
  assert.equal(localTime(''), null);
  assert.equal(taskRunMs({ started_at: '2026-12-01 10:00:00', finished_at: '2026-12-01 10:02:30' }), 150_000);
  assert.equal(taskRunMs({ started_at: '2026-12-01 10:00:00', finished_at: '' }), null);
});

test('a task: the median of its last successful runs; under a second reads as one', () => {
  const runs = [
    taskRun('running', '2026-12-01 10:00:00', ''),
    taskRun('ok', '2026-11-30 10:00:00', '2026-11-30 10:01:00'),
    taskRun('failed', '2026-11-29 10:00:00', '2026-11-29 11:00:00'),
    taskRun('ok', '2026-11-28 10:00:00', '2026-11-28 10:03:00'),
    taskRun('partial', '2026-11-27 10:00:00', '2026-11-27 10:09:00'),
    taskRun('ok', '2026-11-26 10:00:00', '2026-11-26 10:02:00'),
  ];
  assert.deepEqual(taskEstimate(runs), { ms: 120_000, runs: 3 });
  assert.deepEqual(taskEstimate([taskRun('ok', '2026-11-30 10:00:00', '2026-11-30 10:00:00')]), { ms: 1_000, runs: 1 });
  assert.equal(taskEstimate([taskRun('failed', '2026-11-30 10:00:00', '2026-11-30 10:00:09')]), null);
});

test('a running job or task against its estimate, past it, or the elapsed time alone', () => {
  const e = { ms: 200_000, runs: 12 };
  assert.deepEqual(runningAgainst(50_000, e, t, ms, ms), { text: 'scheduled:eta.running{elapsed=50000ms,estimate=200000ms}', fraction: 0.25, over: false });
  assert.deepEqual(runningAgainst(250_000, e, t, ms, ms), { text: 'scheduled:eta.over{elapsed=250000ms,estimate=200000ms}', fraction: 1, over: true });
  assert.deepEqual(runningAgainst(50_000, null, t, ms, ms), { text: 'scheduled:eta.elapsedOnly{elapsed=50000ms}', fraction: null, over: false });
});
