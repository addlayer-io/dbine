// "Ejecutar paso a paso": the editor runs a script one statement at a time,
// as a debugger steps through code. The units are the ones a whole run goes
// through (`split_script` without `statements`: the driver's own split), each
// sent on the tab's session as one unit (`mode: 'unit'`), so transactions,
// temp tables and variables carry over exactly as in a whole run, and each
// one's results land where a whole run puts them. This file is the stepping
// itself, with no Vue or Tauri in it: QueryView gives it the split and the run.

import type { ScriptUnit } from '../api/types';

/** A statement to step through, with its place in the editor's text. */
export interface StepUnit {
  /** What runs: the unit as the driver cut it. */
  text: string;
  /** Where it is in the editor's text (JS string indices). */
  from: number;
  to: number;
  /** 1-based line in the editor. */
  line: number;
  /** `GO 3`: its batch runs 3 times. */
  repeat: number;
}

/** `ready`: waiting at `index` for the user. `running`: `index` runs.
 *  `failed`: `index` failed (Retry / Skip / Stop). `done`: past the last one.
 *  `stopped`: the user stopped it, or the text changed (`edited`). */
export type StepStatus = 'ready' | 'running' | 'failed' | 'done' | 'stopped';

export interface StepState {
  units: StepUnit[];
  index: number;
  status: StepStatus;
  /** The editor's text when it started: any change ends the stepping. */
  doc: string;
  /** The last failure's message (`failed`). */
  error: string | null;
  executed: number;
  skipped: number;
  /** Stopped because the text changed. */
  edited: boolean;
  /** "Ejecutar el resto" is going on. */
  toEnd: boolean;
}

/** How a statement's run ended. `declined`: it asked for a confirmation
 *  that the user refused, so nothing ran (it stays the current one). */
export type StepResult = { kind: 'ok' } | { kind: 'error'; message: string } | { kind: 'declined' };

/** The engines whose editor sends a script in one request by nature, where
 *  running it a statement at a time would not be the same run: Snowflake
 *  (the SQL API gives every request a session of its own: temp tables and
 *  transactions would be lost between steps), BigQuery (a script is one job
 *  whose variables and blocks span its statements) and InfluxDB 2's Flux
 *  (a query is one pipeline, with no statements). docs/engine-support.md. */
export const NO_STEP_ENGINES: readonly string[] = ['snowflake', 'bigquery', 'influxdb'];

export function stepAvailable(driverId: string | null | undefined): boolean {
  return !!driverId && !NO_STEP_ENGINES.includes(driverId);
}

/** The units of `script` (split as a whole run splits it) that the server
 *  runs, placed in the editor: `base` is where `script` starts there.
 *  Client commands (`DELIMITER //`, `SET TERM`) are the splitter's, already
 *  applied: a whole run doesn't send them either. */
export function stepUnits(units: ScriptUnit[], base: number, lineOf: (pos: number) => number): StepUnit[] {
  return units
    .filter((u) => u.kind !== 'client_command' && u.text.trim())
    .map((u) => ({ text: u.text, from: base + u.start, to: base + u.end, line: lineOf(base + u.start), repeat: Math.max(1, u.repeat || 1) }));
}

/** The split a whole run goes through: the driver's own units. (`statements:
 *  true` is the statement-at-cursor split, which also cuts a T-SQL batch at
 *  its `;`: a batch must run whole, as in the script.) */
export type StepSplit = (a: { sql: string; statements: boolean }) => Promise<ScriptUnit[]>;

/** The statements of `script` to step through (see `stepUnits`). A unit the
 *  splitter rejects (`GO 99999999999`) throws its message: a whole run runs
 *  nothing of such a script either. */
export async function loadStepUnits(split: StepSplit, script: string, base: number, lineOf: (pos: number) => number): Promise<StepUnit[]> {
  const units = await split({ sql: script, statements: false });
  const bad = units.find((u) => u.error);
  if (bad?.error) throw new Error(bad.error);
  return stepUnits(units, base, lineOf);
}

/** A new stepping over `units`, or null when there is nothing to run. */
export function startStepping(units: StepUnit[], doc: string): StepState | null {
  if (!units.length) return null;
  return { units, index: 0, status: 'ready', doc, error: null, executed: 0, skipped: 0, edited: false, toEnd: false };
}

/** The statement the stepping is at (null once it's over). */
export function currentUnit(s: StepState | null): StepUnit | null {
  if (!s || s.status === 'done' || s.status === 'stopped') return null;
  return s.units[s.index] ?? null;
}

/** It can still go on (not running, not over). */
export function canAct(s: StepState | null): boolean {
  return !!s && (s.status === 'ready' || s.status === 'failed');
}

function advance(s: StepState, ran: boolean): StepState {
  const index = s.index + 1;
  const counts = ran ? { executed: s.executed + 1 } : { skipped: s.skipped + 1 };
  return { ...s, ...counts, index, error: null, status: index >= s.units.length ? 'done' : 'ready' };
}

/** The current statement starts running ("Ejecutar esta", "Reintentar"). */
export function stepBegin(s: StepState): StepState {
  return canAct(s) ? { ...s, status: 'running', error: null } : s;
}

/** The running statement ended. An error stops there (with "Ejecutar el
 *  resto" too); a refused confirmation leaves it the current one. */
export function stepEnded(s: StepState, r: StepResult): StepState {
  if (s.status !== 'running') return s;
  if (r.kind === 'ok') return advance(s, true);
  if (r.kind === 'declined') return { ...s, status: 'ready', toEnd: false };
  return { ...s, status: 'failed', error: r.message, toEnd: false };
}

/** "Omitir": on to the next one without running this one. */
export function stepSkip(s: StepState): StepState {
  return canAct(s) ? advance({ ...s, toEnd: false }, false) : s;
}

/** "Detener": over; what already ran stays as it is (an open transaction
 *  stays open, as after a whole run). */
export function stepStop(s: StepState): StepState {
  return s.status === 'done' ? s : { ...s, status: 'stopped', toEnd: false };
}

/** The editor's text changed: the statements' places no longer hold, so the
 *  stepping stops (a statement already running ends first, its results kept). */
export function stepTextChanged(s: StepState, doc: string): StepState {
  if (doc === s.doc || s.status === 'done' || s.status === 'stopped') return s;
  return { ...s, status: 'stopped', edited: true, toEnd: false };
}

/** Drives a stepping: `run` executes one statement (on the tab's session),
 *  `onChange` gets every new state. One action at a time: a click while a
 *  statement runs does nothing (Cancel is the editor's own). */
export class Stepper {
  state: StepState;
  private readonly run: (u: StepUnit) => Promise<StepResult>;
  private readonly onChange: (s: StepState) => void;

  constructor(state: StepState, run: (u: StepUnit) => Promise<StepResult>, onChange: (s: StepState) => void) {
    this.state = state;
    this.run = run;
    this.onChange = onChange;
    onChange(state);
  }

  private set(s: StepState) {
    this.state = s;
    this.onChange(s);
  }

  /** Run the current statement and stop at the next one ("Ejecutar esta"; on a failed one, "Reintentar"). */
  async next(): Promise<void> {
    if (!canAct(this.state)) return;
    const unit = this.state.units[this.state.index];
    this.set(stepBegin(this.state));
    let r: StepResult;
    try {
      r = await this.run(unit);
    } catch (e) {
      r = { kind: 'error', message: e instanceof Error ? e.message : String(e) };
    }
    // Stopped (or the text changed) while it ran: its results stay, the stepping is over.
    if (this.state.status !== 'running') return;
    this.set(stepEnded(this.state, r));
  }

  /** Run from the current statement to the end, stopping at an error ("Ejecutar el resto"). */
  async rest(): Promise<void> {
    if (!canAct(this.state)) return;
    this.set({ ...this.state, toEnd: true });
    while (this.state.toEnd && this.state.status === 'ready') await this.next();
    if (this.state.toEnd) this.set({ ...this.state, toEnd: false });
  }

  skip() {
    this.set(stepSkip(this.state));
  }

  stop() {
    this.set(stepStop(this.state));
  }

  /** The editor's text is now `doc`. */
  textChanged(doc: string) {
    const s = stepTextChanged(this.state, doc);
    if (s !== this.state) this.set(s);
  }
}
