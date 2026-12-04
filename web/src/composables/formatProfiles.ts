import type { FormatOptions } from 'sql-formatter';
import { useSettingsStore } from '../stores/settings';
import { rt } from './i18nLabels';

// The formatter's profiles: named sets of sql-formatter options. The built-in
// one (`DEFAULT_PROFILE`) gives exactly the output DBine had before profiles
// existed, is never stored and can't be edited. sql-formatter itself is only a
// type import here: it loads on the first format (formatCode.ts).

export type LetterCase = 'preserve' | 'upper' | 'lower';
export type FormatIndentStyle = 'standard' | 'tabularLeft' | 'tabularRight';

export interface FormatProfile {
  id: string;
  name: string;
  keywordCase: LetterCase;
  dataTypeCase: LetterCase;
  functionCase: LetterCase;
  identifierCase: LetterCase;
  tabWidth: number;
  useTabs: boolean;
  indentStyle: FormatIndentStyle;
  logicalOperatorNewline: 'before' | 'after';
  expressionWidth: number;
  linesBetweenQueries: number;
  denseOperators: boolean;
  newlineBeforeSemicolon: boolean;
}

export const DEFAULT_PROFILE_ID = 'default';

/** Today's output: tabWidth 2, case preserved, one blank line between
 *  statements; every other option at sql-formatter 15.10's default. The UI
 *  shows its name as `format:defaultName`. */
export const DEFAULT_PROFILE: Readonly<FormatProfile> = Object.freeze({
  id: DEFAULT_PROFILE_ID,
  name: '',
  keywordCase: 'preserve',
  dataTypeCase: 'preserve',
  functionCase: 'preserve',
  identifierCase: 'preserve',
  tabWidth: 2,
  useTabs: false,
  indentStyle: 'standard',
  logicalOperatorNewline: 'before',
  expressionWidth: 50,
  linesBetweenQueries: 1,
  denseOperators: false,
  newlineBeforeSemicolon: false,
});

/** The numbers' ranges, inclusive. sql-formatter throws on an
 *  expressionWidth of 0, so nothing below 20 gets through. */
export const PROFILE_LIMITS = {
  tabWidth: [1, 8],
  expressionWidth: [20, 200],
  linesBetweenQueries: [0, 5],
} as const;

export type ProfileOptions = Omit<FormatOptions, 'params' | 'paramTypes'>;

/** The sql-formatter options of a profile (no language, no params). */
export function toFormatOptions(p: FormatProfile): ProfileOptions {
  return {
    tabWidth: p.tabWidth,
    useTabs: p.useTabs,
    keywordCase: p.keywordCase,
    dataTypeCase: p.dataTypeCase,
    functionCase: p.functionCase,
    identifierCase: p.identifierCase,
    indentStyle: p.indentStyle,
    logicalOperatorNewline: p.logicalOperatorNewline,
    expressionWidth: p.expressionWidth,
    linesBetweenQueries: p.linesBetweenQueries,
    denseOperators: p.denseOperators,
    newlineBeforeSemicolon: p.newlineBeforeSemicolon,
  };
}

const NAME_MAX = 60;
const CASES: readonly LetterCase[] = ['preserve', 'upper', 'lower'];
const INDENT_STYLES: readonly FormatIndentStyle[] = ['standard', 'tabularLeft', 'tabularRight'];
const LOGICAL: readonly FormatProfile['logicalOperatorNewline'][] = ['before', 'after'];

function oneOf<T>(value: unknown, allowed: readonly T[], fallback: T): T {
  return allowed.includes(value as T) ? (value as T) : fallback;
}

function bool(value: unknown, fallback: boolean): boolean {
  return typeof value === 'boolean' ? value : fallback;
}

function num(value: unknown, [min, max]: readonly [number, number], fallback: number): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return fallback;
  return Math.min(max, Math.max(min, Math.round(value)));
}

/** A stored or imported profile, cleaned: null without a name; enums and
 *  booleans that aren't valid take the default; numbers are rounded and
 *  clamped to `PROFILE_LIMITS`; unknown keys are dropped. */
export function normalizeProfile(raw: unknown, id: string): FormatProfile | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (typeof r.name !== 'string') return null;
  const name = r.name.trim().slice(0, NAME_MAX).trim();
  if (!name) return null;
  const d = DEFAULT_PROFILE;
  return {
    id,
    name,
    keywordCase: oneOf(r.keywordCase, CASES, d.keywordCase),
    dataTypeCase: oneOf(r.dataTypeCase, CASES, d.dataTypeCase),
    functionCase: oneOf(r.functionCase, CASES, d.functionCase),
    identifierCase: oneOf(r.identifierCase, CASES, d.identifierCase),
    tabWidth: num(r.tabWidth, PROFILE_LIMITS.tabWidth, d.tabWidth),
    useTabs: bool(r.useTabs, d.useTabs),
    indentStyle: oneOf(r.indentStyle, INDENT_STYLES, d.indentStyle),
    logicalOperatorNewline: oneOf(r.logicalOperatorNewline, LOGICAL, d.logicalOperatorNewline),
    expressionWidth: num(r.expressionWidth, PROFILE_LIMITS.expressionWidth, d.expressionWidth),
    linesBetweenQueries: num(r.linesBetweenQueries, PROFILE_LIMITS.linesBetweenQueries, d.linesBetweenQueries),
    denseOperators: bool(r.denseOperators, d.denseOperators),
    newlineBeforeSemicolon: bool(r.newlineBeforeSemicolon, d.newlineBeforeSemicolon),
  };
}

/** The settings preview's sample: a bit of every option's territory. */
export const PREVIEW_SQL = `select o.id, upper(c.name) as customer, cast(o.total as decimal(10,2)) as total, count(*) over (partition by c.id) as orders
from orders o join customers c on c.id = o.customer_id
where o.status = 'paid' and (o.total > {{min_total}} or c.vip = true) and o.created_at >= current_date - 30
order by total desc;
update customers set vip = true where id in (select customer_id from orders group by customer_id having sum(total) > 1000);
`;

// -- in the settings ---------------------------------------------------------------------------------
// All synced (none under `local.`): a team's style follows the user.

/** The user's profiles (`FormatProfile[]`); the built-in one is never stored. */
export const FORMAT_PROFILES_SETTING = 'editor.format.profiles';
/** The profile in use by default (an id; absent means the built-in one). */
export const FORMAT_ACTIVE_SETTING = 'editor.format.active';
/** A connection's own profile: `Record<connectionId, profileId>`. */
export const FORMAT_BY_CONNECTION_SETTING = 'editor.format.byConnection';
/** Format multi-line SQL as it is pasted (off by default). */
export const FORMAT_ON_PASTE_SETTING = 'editor.format.onPaste';

function byId(profiles: FormatProfile[], id: string | undefined): FormatProfile | null {
  if (!id) return null;
  if (id === DEFAULT_PROFILE_ID) return DEFAULT_PROFILE;
  return profiles.find((p) => p.id === id) ?? null;
}

/** The profile that formats: the connection's, else the active one, else the
 *  built-in. An id whose profile was deleted is skipped. */
export function resolveProfile(
  profiles: FormatProfile[],
  active: string,
  byConnection: Record<string, string>,
  connectionId?: string | null,
): FormatProfile {
  return (connectionId ? byId(profiles, byConnection[connectionId]) : null) ?? byId(profiles, active) ?? DEFAULT_PROFILE;
}

/** A profile object whose name is missing or blank, with `name` instead. */
const named = (x: Record<string, unknown>, name: string) => (typeof x.name === 'string' && x.name.trim() ? x : { ...x, name });

/** The user's profiles as stored, cleaned (one stored without a name keeps
 *  its id, so its connections, with the default name). */
export function storedProfiles(): FormatProfile[] {
  const raw = useSettingsStore().get<unknown>(FORMAT_PROFILES_SETTING, []);
  if (!Array.isArray(raw)) return [];
  const fallback = rt('format:newName');
  const read = raw
    .filter((x): x is { id: string } => !!x && typeof x === 'object' && typeof x.id === 'string' && x.id !== DEFAULT_PROFILE_ID)
    .map((x) => normalizeProfile(named(x, fallback), x.id))
    .filter((p): p is FormatProfile => !!p);
  return withUniqueNames(read, fallback);
}

/** The profile a tab on `connectionId` formats with (none: the active one). */
export function profileFor(connectionId?: string | null): FormatProfile {
  const settings = useSettingsStore();
  return resolveProfile(
    storedProfiles(),
    settings.get<string>(FORMAT_ACTIVE_SETTING, DEFAULT_PROFILE_ID),
    settings.get<Record<string, string>>(FORMAT_BY_CONNECTION_SETTING, {}),
    connectionId,
  );
}

// -- JSON export and import -----------------------------------------------------------------------------

const FILE_KIND = 'format-profiles';
const FILE_MAX_PROFILES = 100;

const withoutId = ({ id: _id, ...rest }: FormatProfile): Omit<FormatProfile, 'id'> => rest;
const nameKey = (name: string) => name.trim().toLowerCase();

/** The profiles as a file to share (ids stay out: they are this install's). */
export function exportProfiles(profiles: FormatProfile[]): string {
  return JSON.stringify({ dbine: FILE_KIND, version: 1, profiles: profiles.map(withoutId) }, null, 2) + '\n';
}

/** A profiles file read and cleaned. Every profile in it is kept: one without
 *  a name gets the default name, one whose name came earlier in the file a
 *  free one (`B (2)`), both free among `current` too, so they never replace
 *  one of the user's. Throws `format:import.invalid` for anything that isn't
 *  such a file. */
export function parseProfiles(text: string, current: FormatProfile[] = []): Omit<FormatProfile, 'id'>[] {
  const invalid = () => new Error(rt('format:import.invalid'));
  let data: unknown;
  try {
    data = JSON.parse(text);
  } catch {
    throw invalid();
  }
  if (!data || typeof data !== 'object' || Array.isArray(data)) throw invalid();
  const file = data as { dbine?: unknown; profiles?: unknown };
  if (file.dbine !== FILE_KIND || !Array.isArray(file.profiles) || file.profiles.length > FILE_MAX_PROFILES) throw invalid();
  const fallback = rt('format:newName');
  const read: { profile: FormatProfile; named: boolean }[] = [];
  for (const x of file.profiles) {
    if (!x || typeof x !== 'object' || Array.isArray(x)) continue;
    const hasName = typeof x.name === 'string' && !!x.name.trim();
    const profile = normalizeProfile(named(x as Record<string, unknown>, fallback), '');
    if (profile) read.push({ profile, named: hasName });
  }
  // The names the file gives on purpose (the first time each), and the user's.
  const fileNames = new Set<string>();
  const first = new Set<FormatProfile>();
  for (const r of read) {
    const key = nameKey(r.profile.name);
    if (!r.named || fileNames.has(key)) continue;
    fileNames.add(key);
    first.add(r.profile);
  }
  const taken = new Set([...current.map((p) => nameKey(p.name)), ...fileNames]);
  return read.map(({ profile }) => {
    if (first.has(profile)) return withoutId(profile);
    const name = freeNameIn(profile.name, taken);
    taken.add(nameKey(name));
    return withoutId({ ...profile, name });
  });
}

/** Imported profiles merged into the user's: one with a name already used
 *  (ignoring case and spaces) replaces it in place and keeps its id, so the
 *  connections that use it still do; the rest are added with a new id. */
export function mergeProfiles(
  current: FormatProfile[],
  incoming: Omit<FormatProfile, 'id'>[],
  newId: () => string,
): { profiles: FormatProfile[]; added: number; replaced: number } {
  const profiles = [...current];
  let added = 0;
  let replaced = 0;
  for (const p of incoming) {
    const i = profiles.findIndex((x) => nameKey(x.name) === nameKey(p.name));
    if (i >= 0) {
      profiles[i] = { ...p, id: profiles[i].id };
      replaced++;
    } else {
      profiles.push({ ...p, id: newId() });
      added++;
    }
  }
  return { profiles, added, replaced };
}

// -- names ----------------------------------------------------------------------------------------------

/** What's wrong with a profile's name: none, or one another profile (not
 *  `id` itself) already has, ignoring case and spaces. */
export function profileNameError(profiles: FormatProfile[], name: string, id: string): 'empty' | 'taken' | null {
  const key = nameKey(name);
  if (!key) return 'empty';
  return profiles.some((p) => p.id !== id && nameKey(p.name) === key) ? 'taken' : null;
}

/** `base`, or `base (2)`, `base (3)`… : the first name no profile has. */
export function freeName(base: string, profiles: FormatProfile[]): string {
  return freeNameIn(base, new Set(profiles.map((p) => nameKey(p.name))));
}

function freeNameIn(base: string, taken: ReadonlySet<string>): string {
  const b = base.trim().slice(0, NAME_MAX - 5).trim();
  let name = base.trim();
  for (let n = 2; taken.has(nameKey(name)); n++) name = `${b} (${n})`;
  return name;
}

/** The profiles as they are saved: a blank name becomes `fallback` and a name
 *  an earlier profile has (ignoring case and spaces) a free one, so nothing
 *  is ever dropped or ambiguous. Copies; the list is left as typed. */
export function withUniqueNames(profiles: FormatProfile[], fallback: string): FormatProfile[] {
  const keep = new Set<FormatProfile>();
  const taken = new Set<string>();
  for (const p of profiles) {
    const key = nameKey(p.name);
    if (key && !taken.has(key)) {
      keep.add(p);
      taken.add(key);
    }
  }
  return profiles.map((p) => {
    if (keep.has(p)) return { ...p };
    const name = freeNameIn(nameKey(p.name) ? p.name : fallback, taken);
    taken.add(nameKey(name));
    return { ...p, name };
  });
}

/** The settings' number fields: the profile's limits, and a step for the
 *  arrows only. Never `stepStrictly`: it would snap a stored value (an
 *  imported 47) to the step and save it changed. */
export const NUMBER_FIELDS: Record<'tabWidth' | 'expressionWidth' | 'linesBetweenQueries', { min: number; max: number; step: number; stepStrictly?: boolean }> = {
  tabWidth: { min: PROFILE_LIMITS.tabWidth[0], max: PROFILE_LIMITS.tabWidth[1], step: 1 },
  expressionWidth: { min: PROFILE_LIMITS.expressionWidth[0], max: PROFILE_LIMITS.expressionWidth[1], step: 5 },
  linesBetweenQueries: { min: PROFILE_LIMITS.linesBetweenQueries[0], max: PROFILE_LIMITS.linesBetweenQueries[1], step: 1 },
};

// -- per connection -------------------------------------------------------------------------------------

/** A copy of the per-connection map with `connectionId` set to `profileId`;
 *  null or '' removes it (the connection follows the profile in use). */
export function withConnectionProfile(map: Record<string, string>, connectionId: string, profileId: string | null): Record<string, string> {
  const next = { ...map };
  if (profileId) next[connectionId] = profileId;
  else delete next[connectionId];
  return next;
}

/** The profile chosen for a connection: '' when none, or when its profile
 *  was deleted (either way it formats with the one in use). */
export function connectionProfileId(connectionId: string): string {
  const id = useSettingsStore().get<Record<string, string>>(FORMAT_BY_CONNECTION_SETTING, {})[connectionId] ?? '';
  return id === DEFAULT_PROFILE_ID || storedProfiles().some((p) => p.id === id) ? id : '';
}

/** Choose a connection's profile (null: the one in use); written only when it changes. */
export async function setConnectionProfile(connectionId: string, profileId: string | null): Promise<void> {
  const settings = useSettingsStore();
  const map = settings.get<Record<string, string>>(FORMAT_BY_CONNECTION_SETTING, {});
  if ((map[connectionId] ?? '') === (profileId ?? '')) return;
  await settings.set(FORMAT_BY_CONNECTION_SETTING, withConnectionProfile(map, connectionId, profileId));
}
