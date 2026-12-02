// How long a run is likely to take (#231): the query editor's estimate
// before and while it runs, and the usual duration of a server job or a
// scheduled task. Pure (no Vue, no Pinia, no i18n) so plain node tests it:
// the texts take the translator and the duration formatters as arguments
// (`t`, `formatDuration` and `formatElapsed` in the app).
//
// The editor's estimate comes from the backend (`query_estimate` before a
// run, `query-estimate` at its start), statement by statement; a script's is
// the sum of the statements that have one. While a statement runs, the
// engine's own progress (`query-engine-progress`) wins over the estimate
// where it gives a percent or a remaining time. Jobs and tasks: the median
// of their last successful runs.

import type { JobOutcome, JobRun } from '../api/jobs';
import type { TaskRun } from '../api/scheduled';
import type { QueryEstimate, StatementProgress } from '../api/types';

export type Translate = (key: string, opts?: Record<string, unknown>) => string;
/** How a duration reads ("250 ms", "2 min 10 s"). */
export type Duration = (ms: number) => string;

/** At most this many recent successful runs make a job's or a task's estimate. */
export const RECENT_RUNS = 20;

/** The median, or null without values. */
export function median(values: readonly number[]): number | null {
  const v = values.filter((x) => Number.isFinite(x) && x >= 0).sort((a, b) => a - b);
  if (!v.length) return null;
  const m = v.length >> 1;
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
}

export interface Against {
  /** The bar's share, 0 to 1: full once past the estimate. */
  fraction: number;
  /** It's taking longer than estimated. */
  over: boolean;
  /** What's left: never negative. */
  remainingMs: number;
}

/** Elapsed time against an expected one; null without an expected time. */
export function against(elapsedMs: number, expectedMs: number | null | undefined): Against | null {
  if (expectedMs == null || !(expectedMs > 0)) return null;
  const e = Math.max(0, elapsedMs);
  return { fraction: Math.min(1, e / expectedMs), over: e > expectedMs, remainingMs: Math.max(0, expectedMs - e) };
}

// -- the query editor ---------------------------------------------------------------------------

export interface EstimateSummary {
  /** The sum of the statements that have an estimate. */
  totalMs: number;
  /** Statements in the text, and how many have no estimate. */
  statements: number;
  unknown: number;
  /** Statements with an estimate, by where it comes from. */
  history: number;
  similar: number;
  engine: number;
  /** The past runs behind it (a script's: all its statements'). */
  runs: number;
  /** The engine statistics it read ("pg_stat_statements"…), once each. */
  engineSources: string[];
}

/** What the status bar says of an estimate; null when no statement has one. */
export function summarize(e: QueryEstimate | null | undefined): EstimateSummary | null {
  if (!e) return null;
  const known = e.statements.filter((s) => s.ms != null && s.ms >= 0);
  if (!known.length) return null;
  const by = (source: string) => known.filter((s) => (s.source ?? 'history') === source);
  const engine = by('engine');
  return {
    totalMs: known.reduce((n, s) => n + (s.ms ?? 0), 0),
    statements: e.statements.length,
    unknown: Number.isFinite(e.unknown) ? Math.max(0, e.unknown) : e.statements.length - known.length,
    history: by('history').length,
    similar: by('similar').length,
    engine: engine.length,
    runs: known.reduce((n, s) => n + Math.max(0, s.runs || 0), 0),
    engineSources: [...new Set(engine.map((s) => s.engine_source).filter((x): x is string => !!x))],
  };
}

/** "≈ 2 min 10 s", "≈ 2 min (similar)", and "o más" when some statements have none. */
export function estimateLabel(s: EstimateSummary, t: Translate, duration: Duration): string {
  const similar = s.similar > 0;
  const key = s.unknown > 0 ? (similar ? 'approxMoreSimilar' : 'approxMore') : similar ? 'approxSimilar' : 'approx';
  return t(`query:eta.${key}`, { duration: duration(s.totalMs) });
}

/** Where the estimate comes from, one sentence per line. */
export function estimateTip(s: EstimateSummary, t: Translate): string[] {
  const lines: string[] = [];
  const sources = s.engineSources.join(', ');
  if (s.statements <= 1) {
    if (s.engine) {
      lines.push(s.runs > 0 ? t('query:eta.tip.engine', { count: s.runs, source: sources }) : t('query:eta.tip.enginePlan', { source: sources }));
    } else if (s.similar) {
      lines.push(t('query:eta.tip.similar', { count: s.runs }));
    } else {
      lines.push(t('query:eta.tip.history', { count: s.runs }));
    }
  } else {
    lines.push(t('query:eta.tip.script'));
    if (s.history) lines.push(t('query:eta.tip.scriptHistory', { count: s.history }));
    if (s.similar) lines.push(t('query:eta.tip.scriptSimilar', { count: s.similar }));
    if (s.engine) lines.push(t('query:eta.tip.scriptEngine', { count: s.engine, sources }));
  }
  if (s.unknown > 0) lines.push(t('query:eta.tip.unknown', { count: s.unknown }));
  return lines;
}

/** The engine's last report for the running statement. */
export interface EngineReport {
  statement: number;
  progress: StatementProgress | null;
}

export type RunningEta =
  | { kind: 'none' }
  | { kind: 'estimate'; summary: EstimateSummary; fraction: number; over: boolean; remainingMs: number }
  | {
    kind: 'engine';
    /** The bar's share; null: nothing to draw. */
    fraction: number | null;
    percent: number | null;
    remainingMs: number | null;
    phase: string | null;
    source: string;
    /** The statement it's about, and the run's statement count (0: unknown). */
    statement: number;
    statements: number;
  };

const finite = (x: number | null | undefined): x is number => x != null && Number.isFinite(x);

/** The clock's state while a run goes on: the engine's own numbers when it
 *  reports a percent or a remaining time, else elapsed against the estimate,
 *  else nothing but the clock. */
export function runningEta(elapsedMs: number, estimate: QueryEstimate | null | undefined, engine: EngineReport | null | undefined): RunningEta {
  const p = engine?.progress;
  const percent = finite(p?.percent) ? Math.min(100, Math.max(0, p.percent)) : null;
  const remaining = finite(p?.remaining_ms) ? Math.max(0, p.remaining_ms) : null;
  if (engine && p && (percent != null || remaining != null)) {
    const elapsed = Math.max(0, elapsedMs);
    let fraction: number | null = null;
    if (percent != null) fraction = percent / 100;
    else if (remaining != null && elapsed + remaining > 0) fraction = elapsed / (elapsed + remaining);
    return {
      kind: 'engine', fraction, percent, remainingMs: remaining, phase: p.phase?.trim() || null, source: p.source,
      statement: engine.statement, statements: estimate?.statements.length ?? 0,
    };
  }
  const summary = summarize(estimate);
  const a = summary ? against(elapsedMs, summary.totalMs) : null;
  if (!summary || !a) return { kind: 'none' };
  return { kind: 'estimate', summary, ...a };
}

/** What the clock shows: `clock` (hh:mm:ss) alone, against the estimate, or
 *  with the engine's percent and remaining time. */
export function runningLabel(s: RunningEta, clock: string, t: Translate, duration: Duration): string {
  if (s.kind === 'estimate') {
    const estimate = t('query:eta.approx', { duration: duration(s.summary.totalMs) });
    return t(s.over ? 'query:eta.running.over' : 'query:eta.running.estimate', { elapsed: clock, estimate });
  }
  if (s.kind === 'engine') {
    const percent = s.percent != null ? Math.floor(s.percent) : null;
    const remaining = s.remainingMs != null ? duration(s.remainingMs) : null;
    if (percent != null && remaining != null) return t('query:eta.running.percentRemaining', { elapsed: clock, percent, remaining });
    if (percent != null) return t('query:eta.running.percent', { elapsed: clock, percent });
    if (remaining != null) return t('query:eta.running.remaining', { elapsed: clock, remaining });
  }
  return clock;
}

/** The clock's tooltip lines past "Tiempo de ejecución". */
export function runningTip(s: RunningEta, t: Translate, duration: Duration): string[] {
  if (s.kind === 'estimate') {
    const estimate = t('query:eta.approx', { duration: duration(s.summary.totalMs) });
    const first = s.over ? t('query:eta.runTip.over', { estimate }) : t('query:eta.runTip.left', { remaining: duration(s.remainingMs) });
    return [first, ...estimateTip(s.summary, t)];
  }
  if (s.kind === 'engine') {
    const lines = [s.phase ? t('query:eta.runTip.enginePhase', { source: s.source, phase: s.phase }) : t('query:eta.runTip.engine', { source: s.source })];
    if (s.statements > 1) lines.push(t('query:eta.runTip.statement', { n: s.statement + 1, total: s.statements }));
    if (s.remainingMs != null) lines.push(t('query:eta.runTip.left', { remaining: duration(s.remainingMs) }));
    return lines;
  }
  return [];
}

// -- server jobs and scheduled tasks ------------------------------------------------------------

export interface DurationEstimate {
  /** The median of the runs below, ms. */
  ms: number;
  /** How many successful runs it's based on (at most `RECENT_RUNS`). */
  runs: number;
}

/** Newest first by `at`; runs without a time keep their order, after the rest. */
function newestFirst<T>(runs: readonly T[], at: (r: T) => number | null): T[] {
  return runs
    .map((r, i) => ({ r, i, t: at(r) }))
    .sort((a, b) => {
      if (a.t != null && b.t != null && a.t !== b.t) return b.t - a.t;
      if ((a.t == null) !== (b.t == null)) return a.t == null ? 1 : -1;
      return a.i - b.i;
    })
    .map((x) => x.r);
}

const utc = (iso: string | null | undefined) => {
  const t = iso ? Date.parse(iso) : NaN;
  return Number.isNaN(t) ? null : t;
};

/** A server job's usual duration: the median of its last successful runs. */
export function jobEstimate(runs: readonly JobRun[]): DurationEstimate | null {
  const ok = newestFirst(runs.filter((r) => r.outcome === 'succeeded' && finite(r.duration_ms) && r.duration_ms >= 0), (r) => utc(r.started))
    .slice(0, RECENT_RUNS);
  const ms = median(ok.map((r) => r.duration_ms!));
  return ms == null ? null : { ms, runs: ok.length };
}

const LIVE: readonly JobOutcome[] = ['running', 'retrying'];

/** When a running job's current run started (RFC 3339), null when unknown:
 *  the history's running run, else `last_started` when it can only be the
 *  current run's (engines differ: some give the last finished run's). */
export function runningSince(
  job: { running?: boolean; last_started: string | null; last_outcome: JobOutcome | null },
  runs: readonly JobRun[],
): string | null {
  if (!job.running) return null;
  const live = runs.find((r) => LIVE.includes(r.outcome) && r.started);
  if (live) return live.started;
  if (!job.last_started) return null;
  if (job.last_outcome && LIVE.includes(job.last_outcome)) return job.last_started;
  const last = utc(job.last_started);
  const finished = runs.filter((r) => !LIVE.includes(r.outcome)).map((r) => utc(r.started)).filter((x): x is number => x != null);
  return last != null && finished.length && last > Math.max(...finished) ? job.last_started : null;
}

/** A task run's time ("2026-12-01 10:33:00", the computer's local time) in ms. */
export function localTime(text: string | null | undefined): number | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})[ T](\d{2}):(\d{2})(?::(\d{2}))?/.exec(text ?? '');
  if (!m) return null;
  const d = new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +(m[6] ?? 0));
  return Number.isNaN(d.getTime()) ? null : d.getTime();
}

/** How long a finished task run took, ms. */
export function taskRunMs(run: Pick<TaskRun, 'started_at' | 'finished_at'>): number | null {
  const a = localTime(run.started_at);
  const b = localTime(run.finished_at);
  return a != null && b != null && b >= a ? b - a : null;
}

/** A scheduled task's usual duration: the median of its last successful
 *  runs. Their times have whole seconds, so one under a second reads as one. */
export function taskEstimate(runs: readonly TaskRun[]): DurationEstimate | null {
  const ms = newestFirst(runs.filter((r) => r.status === 'ok'), (r) => localTime(r.started_at))
    .map(taskRunMs)
    .filter((x): x is number => x != null)
    .slice(0, RECENT_RUNS);
  const m = median(ms);
  return m == null ? null : { ms: Math.max(1000, m), runs: ms.length };
}

/** A running job or task against its estimate: "1 min 05 s / ≈ 3 min 20 s",
 *  "… más de lo estimado", or the elapsed time alone without an estimate.
 *  `estimate` formats the expected time ("≈ 3 min 20 s"). */
export function runningAgainst(
  elapsedMs: number,
  est: DurationEstimate | null | undefined,
  t: Translate,
  elapsed: Duration,
  estimate: Duration,
): { text: string; fraction: number | null; over: boolean } {
  const a = against(elapsedMs, est?.ms);
  if (!est || !a) return { text: t('scheduled:eta.elapsedOnly', { elapsed: elapsed(elapsedMs) }), fraction: null, over: false };
  return {
    text: t(a.over ? 'scheduled:eta.over' : 'scheduled:eta.running', { elapsed: elapsed(elapsedMs), estimate: estimate(est.ms) }),
    fraction: a.fraction,
    over: a.over,
  };
}
