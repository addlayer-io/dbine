// "Comparar configuración" (docs/config-compare.md): two servers' settings
// and extensions side by side, compared on normalized values (`4096` `kB`
// equals `4MB`, `on` equals `true`), and the changes that make one side like
// the other. Pure: the view and the tests use it.
import type {
  Extension, ExtensionChange, ServerSettings, Setting, SettingChange, SettingsChanges,
} from '../api/settings';

export type Side = 'a' | 'b';
export type Status = 'same' | 'changed' | 'onlyA' | 'onlyB';

export interface SettingRow {
  key: string;
  scope: string;
  name: string;
  category: string;
  a?: Setting;
  b?: Setting;
  status: Status;
  /** Either side needs a restart to change it. */
  restart: boolean;
  /** Either side marks it as this host's own (paths, ports…). */
  hostSpecific: boolean;
  /** Either side can't change it. */
  readOnly: boolean;
  /** Either side sealed its value (a secret). */
  sealed: boolean;
}

export interface ExtensionRow {
  key: string;
  scope: string;
  name: string;
  kind: string;
  a?: Extension;
  b?: Extension;
  status: Status;
}

export interface ConfigDiff {
  settings: SettingRow[];
  extensions: ExtensionRow[];
  version: { a: string; b: string; editionA: string; editionB: string; same: boolean };
  counts: Record<Status, number>;
}

// -- Units ------------------------------------------------------------------

/** Bytes per memory unit. Block units (`8kB`, `16MB`) are a number times a unit. */
const BYTES: Record<string, number> = {
  b: 1, byte: 1, bytes: 1, kb: 1024, k: 1024, mb: 1024 ** 2, m: 1024 ** 2, gb: 1024 ** 3, g: 1024 ** 3, tb: 1024 ** 4, t: 1024 ** 4,
  kib: 1024, mib: 1024 ** 2, gib: 1024 ** 3, tib: 1024 ** 4,
};
/** Milliseconds per time unit. */
const MS: Record<string, number> = {
  us: 0.001, µs: 0.001, ms: 1, s: 1000, sec: 1000, second: 1000, seconds: 1000, min: 60_000, minute: 60_000, minutes: 60_000,
  h: 3_600_000, hour: 3_600_000, hours: 3_600_000, d: 86_400_000, day: 86_400_000, days: 86_400_000,
};

/** A unit as a dimension and a factor: `8kB` is bytes × 8192. */
export function unitFactor(unit: string | null | undefined): { dim: 'B' | 'ms'; factor: number } | null {
  if (!unit) return null;
  const m = /^\s*(\d+(?:\.\d+)?)?\s*([a-zµ]+)\s*$/i.exec(unit);
  if (!m) return null;
  const n = m[1] ? Number(m[1]) : 1;
  const u = m[2];
  // `MB` and `ms` differ only in case: memory units keep theirs.
  const lower = u.toLowerCase();
  // A bare `m` is a minute (Elasticsearch's `1m`); `M` is a megabyte.
  if (u === 'm') return { dim: 'ms', factor: n * 60_000 };
  if (lower === 'ms' || lower === 'us' || u === 'µs') return { dim: 'ms', factor: n * MS[lower === 'µs' ? 'µs' : lower] };
  if (lower in BYTES) return { dim: 'B', factor: n * BYTES[lower] };
  if (lower in MS) return { dim: 'ms', factor: n * MS[lower] };
  return null;
}

/** A value with its own unit suffix (`64MB`, `30s`, `1h`), as some engines
 *  write them, in base units. */
function suffixed(value: string): { dim: 'B' | 'ms'; n: number } | null {
  const m = /^\s*(-?\d+(?:\.\d+)?)\s*([a-zµ]+)\s*$/i.exec(value);
  if (!m) return null;
  const f = unitFactor(m[2]);
  return f ? { dim: f.dim, n: Number(m[1]) * f.factor } : null;
}

const TRUE = new Set(['on', 'true', 'yes', '1', 'enabled', 'enable', 't', 'y']);
const FALSE = new Set(['off', 'false', 'no', '0', 'disabled', 'disable', 'f', 'n']);

/** What two values are compared by: the same engine meaning gives the same
 *  string. Sealed values compare by their hash. */
export function normalized(s: Setting): string {
  if (s.hash) return `#${s.hash}`;
  const raw = s.value;
  if (raw === null || raw === undefined) return '∅';
  const v = raw.trim();
  const kind = (s.kind ?? '').toLowerCase();
  const lower = v.toLowerCase();
  if (kind === 'bool' || (!kind && (lower === 'on' || lower === 'off'))) {
    if (TRUE.has(lower)) return 'bool:true';
    if (FALSE.has(lower)) return 'bool:false';
  }
  if (kind === 'list') return `list:${v.split(',').map((x) => x.trim()).filter(Boolean).join(',')}`;
  const num = /^-?\d+(?:\.\d+)?(?:e[+-]?\d+)?$/i.test(v) ? Number(v) : null;
  const unit = unitFactor(s.unit);
  if (num !== null) {
    // A negative number is a sentinel (-1: off, unlimited): never scaled.
    if (unit && num >= 0) return `${unit.dim}:${num * unit.factor}`;
    return `n:${num}`;
  }
  const own = suffixed(v);
  if (own) return `${own.dim}:${own.n}`;
  if (kind === 'enum' || kind === 'bool') return `e:${lower}`;
  return `s:${v}`;
}

/** Bytes or milliseconds, shortened (`4 MB`, `1.5 s`). */
function humanBase(dim: 'B' | 'ms', n: number): string {
  const steps: [number, string][] = dim === 'B'
    ? [[1024 ** 4, 'TB'], [1024 ** 3, 'GB'], [1024 ** 2, 'MB'], [1024, 'kB'], [1, 'B']]
    : [[86_400_000, 'd'], [3_600_000, 'h'], [60_000, 'min'], [1000, 's'], [1, 'ms']];
  for (const [size, label] of steps) {
    if (Math.abs(n) >= size) {
      const x = n / size;
      return `${Number.isInteger(x) ? x : x.toFixed(1)} ${label}`;
    }
  }
  return `${n} ${dim}`;
}

/** The value as shown: the engine's own text, with its unit, and the human
 *  size when the unit isn't the obvious one (`16384 × 8kB = 128 MB`). */
export function display(s: Setting | undefined): string {
  if (!s) return '';
  if (s.hash) return '••••••';
  if (s.value === null || s.value === undefined) return '';
  const v = s.value;
  const unit = unitFactor(s.unit);
  const num = /^-?\d+(?:\.\d+)?$/.test(v.trim()) ? Number(v) : null;
  if (unit && num !== null && num >= 0) {
    const human = humanBase(unit.dim, num * unit.factor);
    const own = `${v} ${s.unit}`;
    return human.replace(/\s/g, '') === own.replace(/\s/g, '') ? own : `${own} (${human})`;
  }
  return v;
}

// -- The comparison ---------------------------------------------------------

const settingKey = (s: { scope: string; name: string }) => `${s.scope}\u0000${s.name}`;

/** Two sides' settings, extensions and versions. */
export function compare(a: ServerSettings, b: ServerSettings): ConfigDiff {
  const counts: Record<Status, number> = { same: 0, changed: 0, onlyA: 0, onlyB: 0 };
  const byKey = new Map<string, SettingRow>();
  const row = (s: Setting): SettingRow => {
    const key = settingKey(s);
    let r = byKey.get(key);
    if (!r) {
      r = {
        key, scope: s.scope, name: s.name, category: s.category ?? '', status: 'same',
        restart: false, hostSpecific: false, readOnly: false, sealed: false,
      };
      byKey.set(key, r);
    }
    if (!r.category && s.category) r.category = s.category;
    r.restart ||= s.restart === true;
    r.hostSpecific ||= !!s.host_specific;
    r.readOnly ||= !!s.read_only;
    r.sealed ||= !!s.hash;
    return r;
  };
  for (const s of a.settings) row(s).a = s;
  for (const s of b.settings) row(s).b = s;
  const settings = [...byKey.values()];
  for (const r of settings) {
    r.status = !r.b ? 'onlyA' : !r.a ? 'onlyB' : normalized(r.a) === normalized(r.b) ? 'same' : 'changed';
    counts[r.status]++;
  }
  settings.sort((x, y) => (x.scope === y.scope ? x.name.localeCompare(y.name) : x.scope === 'server' ? -1 : 1));

  const exts = new Map<string, ExtensionRow>();
  const ext = (e: Extension): ExtensionRow => {
    const key = `${e.scope}\u0000${e.kind}\u0000${e.name}`;
    let r = exts.get(key);
    if (!r) { r = { key, scope: e.scope, name: e.name, kind: e.kind, status: 'same' }; exts.set(key, r); }
    return r;
  };
  for (const e of a.extensions) ext(e).a = e;
  for (const e of b.extensions) ext(e).b = e;
  const extensions = [...exts.values()];
  for (const r of extensions) {
    r.status = !r.b ? 'onlyA' : !r.a ? 'onlyB'
      : (r.a.version ?? '') === (r.b.version ?? '') && (r.a.status ?? '') === (r.b.status ?? '') ? 'same' : 'changed';
  }
  extensions.sort((x, y) => x.kind.localeCompare(y.kind) || x.name.localeCompare(y.name));

  return {
    settings, extensions, counts,
    version: {
      a: a.version, b: b.version, editionA: a.edition ?? '', editionB: b.edition ?? '',
      same: a.version === b.version && (a.edition ?? '') === (b.edition ?? ''),
    },
  };
}

// -- What a script changes --------------------------------------------------

/** Why a selected row isn't in the changes. */
export type Skip = 'readOnly' | 'sealed' | 'missingOnTarget' | 'unit';

/** `value` (in `fromUnit`) in `toUnit`, when both are known and it divides
 *  evenly; else `null`. Same or no units: as it is. */
export function convert(value: string, fromUnit?: string | null, toUnit?: string | null): string | null {
  if ((fromUnit ?? '') === (toUnit ?? '')) return value;
  const n = /^-?\d+(?:\.\d+)?$/.test(value.trim()) ? Number(value) : null;
  const from = unitFactor(fromUnit);
  const to = unitFactor(toUnit);
  if (n === null) return value;
  if (!from || !to || from.dim !== to.dim) return null;
  if (n < 0) return value;
  const x = (n * from.factor) / to.factor;
  return Number.isInteger(x) ? String(x) : null;
}

/** The changes that make `target` like the other side, for the selected
 *  rows. Rows that can't be scripted come back in `skipped` with the
 *  reason. Sealed values can't be copied (nobody has them). */
export function changesFor(
  diff: ConfigDiff,
  target: Side,
  selected: Set<string>,
  selectedExtensions: Set<string>,
  database: string | null,
): { changes: SettingsChanges; skipped: { name: string; why: Skip }[] } {
  const source: Side = target === 'a' ? 'b' : 'a';
  const settings: SettingChange[] = [];
  const skipped: { name: string; why: Skip }[] = [];
  for (const r of diff.settings) {
    if (!selected.has(r.key) || r.status === 'same') continue;
    const from = r[source];
    const to = r[target];
    if (!to) { skipped.push({ name: r.name, why: 'missingOnTarget' }); continue; }
    if (to.read_only) { skipped.push({ name: r.name, why: 'readOnly' }); continue; }
    if (r.sealed) { skipped.push({ name: r.name, why: 'sealed' }); continue; }
    let value: string | null = null;
    if (from && from.value !== null && from.value !== undefined) {
      value = convert(from.value, from.unit, to.unit);
      if (value === null) { skipped.push({ name: r.name, why: 'unit' }); continue; }
    }
    // Only on the target: back to its default.
    settings.push({ scope: r.scope, name: r.name, value, unit: to.unit ?? null, restart: to.restart ?? null });
  }
  const extensions: ExtensionChange[] = [];
  for (const r of diff.extensions) {
    if (!selectedExtensions.has(r.key) || r.status === 'same') continue;
    const from = r[source];
    const to = r[target];
    const action = !from ? 'remove' : !to ? 'install' : 'update';
    extensions.push({ scope: r.scope, name: r.name, kind: r.kind, version: from?.version ?? null, action });
  }
  return { changes: { database, settings, extensions }, skipped };
}

// -- Export -----------------------------------------------------------------

export interface ExportLabels {
  title: string;
  /** `a` and `b` are the sides' names: connection (· database) or snapshot. */
  columns: { scope: string; name: string; a: string; b: string; status: string; default: string; source: string; restart: string };
  status: Record<Status, string>;
  scope: (s: string) => string;
  yes: string;
  extensions: string;
  version: string;
}

// A cell a spreadsheet would read as a formula (=, +, -, @, tab, CR) gets a
// leading ': names and values come from the other server. Numbers stay.
const FORMULA = /^[=+\-@\t\r]/;
const NUMBER = /^[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?$/;
function csvCell(raw: string): string {
  const s = FORMULA.test(raw) && !NUMBER.test(raw) ? `'${raw}` : raw;
  return /[",\n\r;]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

/** The rows as CSV (what the view shows: filters applied by the caller). */
export function toCsv(rows: SettingRow[], l: ExportLabels): string {
  const c = l.columns;
  const lines = [[c.scope, c.name, c.a, c.b, c.status, c.default, c.source, c.restart].map(csvCell).join(',')];
  for (const r of rows) {
    lines.push([
      l.scope(r.scope), r.name, display(r.a), display(r.b), l.status[r.status],
      r.a?.default ?? r.b?.default ?? '', [r.a?.source, r.b?.source].filter(Boolean).join(' / '), r.restart ? l.yes : '',
    ].map((x) => csvCell(String(x ?? ''))).join(','));
  }
  return lines.join('\n') + '\n';
}

function esc(s: string): string {
  return s.replace(/[&<>"']/g, (ch) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[ch]!);
}

/** A self-contained HTML report: versions, settings and extensions. */
export function toHtml(diff: ConfigDiff, rows: SettingRow[], exts: ExtensionRow[], l: ExportLabels): string {
  const c = l.columns;
  const tr = (cells: string[], cls = '') => `<tr${cls ? ` class="${cls}"` : ''}>${cells.map((x) => `<td>${esc(x)}</td>`).join('')}</tr>`;
  const v = diff.version;
  const ver = (x: string, e: string) => (e ? `${x} (${e})` : x);
  return `<!DOCTYPE html>
<html><head><meta charset="utf-8"><title>${esc(l.title)}</title>
<style>
body{font:13px/1.4 system-ui,sans-serif;margin:24px;color:#1f2328}
h1{font-size:18px}h2{font-size:15px;margin-top:24px}
table{border-collapse:collapse;width:100%}th,td{border:1px solid #d0d7de;padding:4px 6px;text-align:left;vertical-align:top}
th{background:#f6f8fa}tr.changed td{background:#fff8c5}tr.onlyA td,tr.onlyB td{background:#ddf4ff}
</style></head><body>
<h1>${esc(l.title)}</h1>
<h2>${esc(l.version)}</h2>
<table><tr><th>${esc(c.a)}</th><th>${esc(c.b)}</th></tr>${tr([ver(v.a, v.editionA), ver(v.b, v.editionB)], v.same ? '' : 'changed')}</table>
<h2>${esc(l.title)}</h2>
<table><tr>${[c.scope, c.name, c.a, c.b, c.status, c.default, c.source, c.restart].map((h) => `<th>${esc(h)}</th>`).join('')}</tr>
${rows.map((r) => tr([
    l.scope(r.scope), r.name, display(r.a), display(r.b), l.status[r.status],
    r.a?.default ?? r.b?.default ?? '', [r.a?.source, r.b?.source].filter(Boolean).join(' / '), r.restart ? l.yes : '',
  ], r.status)).join('\n')}
</table>
<h2>${esc(l.extensions)}</h2>
<table><tr>${[c.scope, c.name, c.a, c.b, c.status].map((h) => `<th>${esc(h)}</th>`).join('')}</tr>
${exts.map((r) => tr([l.scope(r.scope), `${r.name} (${r.kind})`, r.a?.version ?? (r.a ? '✓' : ''), r.b?.version ?? (r.b ? '✓' : ''), l.status[r.status]], r.status)).join('\n')}
</table>
</body></html>
`;
}
