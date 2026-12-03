import type { FormatOptions } from 'sql-formatter';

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
