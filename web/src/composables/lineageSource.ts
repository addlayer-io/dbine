// What the lineage's detail panel does for a card of another system (a source outside the database),
// as pure functions: the plan for what the backend resolved, the form's readiness, how a connection is
// found when some are hidden (the lineage's internal ones), and what Settings shows of them.
import type { ConnectionConfig, SavedConnection, SourceMatch, SourceCandidate } from '../api/types';

/** What the panel does with a resolved source:
 *  `follow`: exactly one connection (saved, linked, Enterprise's or the lineage's own): go there now;
 *  `choose`: several: pick one (remembered); `login`: none, and the engine asks for a user and password:
 *  the inline form; `connect`: none, the engine needs no login: show where it points and connect on a
 *  click; `none`: not a server. */
export type SourcePlan =
  | { kind: 'follow'; candidate: SourceCandidate }
  | { kind: 'choose' }
  | { kind: 'login' }
  | { kind: 'connect' }
  | { kind: 'none' };

export function planForSource(m: SourceMatch | null): SourcePlan | null {
  if (!m) return null;
  if (m.status === 'one' && m.candidates[0]) return { kind: 'follow', candidate: m.candidates[0] };
  if (m.status === 'many') return { kind: 'choose' };
  if (!m.prefill) return { kind: 'none' };
  return { kind: m.needs_login ? 'login' : 'connect' };
}

/** The one step taken as the card is selected: going to a connection that already exists. A new one
 *  dials a server named by metadata somebody else wrote, so it always waits for a click. */
export function autoStep(p: SourcePlan): 'follow' | null {
  return p.kind === 'follow' ? 'follow' : null;
}

/** "sqlserver · srv:1433 · ventas": what a new connection would dial (the parsed config, never the
 *  raw source text). */
export function destination(c: ConnectionConfig | null | undefined): string {
  if (!c) return '';
  const host = c.port && c.host.includes(':') ? `[${c.host}]` : c.host;
  return [c.driver, c.port ? `${host}:${c.port}` : host, c.database].filter(Boolean).join(' · ');
}

/** The inline form can connect: it has a user. The password is optional (an engine may take none, or
 *  ask for it when it connects). */
export function loginReady(user: string): boolean {
  return user.trim().length > 0;
}

/** A connection by id among the explorer's and the hidden ones (the lineage's internal connections):
 *  the explorer's list first. Hidden ones are never added to the explorer's list. */
export function lookupConnection<T extends { id: string }>(list: T[], hidden: T[], id: string): T | undefined {
  return list.find((c) => c.id === id) ?? hidden.find((c) => c.id === id);
}

/** "srv-dw01 · indicadores" for the Settings list: where the internal connection points. */
export function internalWhere(c: SavedConnection): string {
  const host = c.config.port ? `${c.config.host}:${c.config.port}` : c.config.host;
  return [host, c.config.database].filter(Boolean).join(' · ');
}
