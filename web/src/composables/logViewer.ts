import type { LogEntry, LogLevel } from '../api/logs';

// Configuración › Logs (components/LogSettings.vue): what the view keeps,
// filters and copies. Entries are kept in the file's order, oldest first;
// the view shows them newest first.

/** Most severe first: a filter at `info` shows error, warn and info. */
export const LEVELS: readonly LogLevel[] = ['error', 'warn', 'info', 'debug', 'trace'];

/** Entries the view holds at most while following; the oldest are let go. */
export const MAX_ENTRIES = 20000;

export interface LogFilter {
  /** The least severe level shown. */
  level: LogLevel;
  /** Case-insensitive, over every line of the entry. */
  text: string;
  /** `all` (or `''`) every source; `app`, `ui`, `driver` (any driver) or `driver:<package>`. */
  source: string;
}

export function matchesFilter(e: LogEntry, f: LogFilter): boolean {
  // A headless entry (the rest of one on another page) has no level: kept.
  if (e.level && LEVELS.indexOf(e.level) > LEVELS.indexOf(f.level)) return false;
  if (f.source && f.source !== 'all') {
    if (f.source === 'driver' ? !e.source.startsWith('driver') : e.source !== f.source) return false;
  }
  const text = f.text.trim().toLowerCase();
  return !text || e.raw.toLowerCase().includes(text);
}

export function filterEntries(entries: readonly LogEntry[], f: LogFilter): LogEntry[] {
  return entries.filter((e) => matchesFilter(e, f));
}

function joined(e: LogEntry, rest: LogEntry): LogEntry {
  return { ...e, raw: `${e.raw}\n${rest.raw}` };
}

/** An older page before what the view holds. When the oldest entry held is
 *  headless, its lines are the end of the older page's last entry. */
export function mergeOlder(older: readonly LogEntry[], held: readonly LogEntry[]): LogEntry[] {
  if (!older.length) return [...held];
  if (held.length && held[0].level === null) {
    return [...older.slice(0, -1), joined(older[older.length - 1], held[0]), ...held.slice(1)];
  }
  return [...older, ...held];
}

/** What follow mode read after what the view holds. A headless first entry
 *  continues the newest one held. */
export function mergeNewer(held: readonly LogEntry[], newer: readonly LogEntry[]): LogEntry[] {
  if (!newer.length) return [...held];
  if (held.length && newer[0].level === null) {
    return [...held.slice(0, -1), joined(held[held.length - 1], newer[0]), ...newer.slice(1)];
  }
  return [...held, ...newer];
}

/** At most `max` entries, the newest; `start` moves to the first one kept so
 *  "Cargar anteriores" reads what was let go again. */
export function capEntries(entries: LogEntry[], start: number, max = MAX_ENTRIES): { entries: LogEntry[]; start: number } {
  if (entries.length <= max) return { entries, start };
  const kept = entries.slice(entries.length - max);
  return { entries: kept, start: kept[0].offset };
}

/** The selected entries as they are in the file, oldest first. */
export function copyText(entries: readonly LogEntry[], selected: ReadonlySet<number>): string {
  return entries.filter((e) => selected.has(e.offset)).map((e) => e.raw).join('\n');
}

/** The message without what the row already shows: a driver host's
 *  `[<package>] ` prefix (the source column names it). */
export function shownMessage(e: LogEntry): string {
  if (!e.source.startsWith('driver:')) return e.message;
  const prefix = `[${e.source.slice('driver:'.length)}] `;
  return e.message.startsWith(prefix) ? e.message.slice(prefix.length) : e.message;
}

/** The driver packages that wrote something, for the source filter. */
export function driverSources(entries: readonly LogEntry[]): string[] {
  const out = new Set<string>();
  for (const e of entries) if (e.source.startsWith('driver:')) out.add(e.source);
  return [...out].sort();
}

/** The offsets from `from` to `to` (both included) in `shown`'s order: a
 *  shift-click selects the run between the two rows. */
export function rangeOffsets(shown: readonly LogEntry[], from: number, to: number): number[] {
  const a = shown.findIndex((e) => e.offset === from);
  const b = shown.findIndex((e) => e.offset === to);
  if (a < 0 || b < 0) return [to];
  const [lo, hi] = a < b ? [a, b] : [b, a];
  return shown.slice(lo, hi + 1).map((e) => e.offset);
}
