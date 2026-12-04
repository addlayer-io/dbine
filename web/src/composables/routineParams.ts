import { shallowReactive, toRaw } from 'vue';
import { functionsApi } from '../api/functions';
import type { FunctionInfo, FunctionKind, ObjectRef, RoutineSignature } from '../api/types';
import { useConnectionsStore } from '../stores/connections';
import { RETRY_MS } from './functionCatalog';

// The parameters of the user's routines (functions and procedures in a
// schema, and every procedure), for signature help and the EXEC/CALL
// snippets: read with `routine_parameters` once per routine (CodeEditor's
// `needRoutine`), for the connection as it is now, as functionCatalog.ts
// keeps the catalog. An engine without them, or a driver host older than
// the call, answers []: that is kept and the catalog's `args` stay in use.
// A failed read is asked again after RETRY_MS.

/** A routine's key in the record CodeEditor's `routines` reads: its
 *  catalog entry's own schema and name, as spelled (PostgreSQL's "Total"
 *  and total are two functions), and whether it is a procedure (MySQL's
 *  function f and procedure f are two routines). */
export const routineKey = (schema: string, name: string, kind: FunctionKind) =>
  `${kind === 'procedure' ? 'p' : 'f'}\u0000${schema}\u0000${name}`;

/** What was asked for, so the same request goes again only after
 *  RETRY_MS: an answer changes what is asked for, a failure doesn't. */
export class AskAgain {
  private at = new Map<string, number>();

  /** Whether to ask for `key` now (`now`: ms). */
  now(key: string, now: number): boolean {
    const last = this.at.get(key);
    if (last !== undefined && now - last < RETRY_MS) return false;
    this.at.set(key, now);
    return true;
  }

  clear(): void {
    this.at.clear();
  }
}

/** Whether a catalog entry is the user's routine, worth reading its
 *  parameters for: it lives in a schema or package, or it is a procedure. */
export function wantsRoutine(f: Pick<FunctionInfo, 'schema' | 'kind'>): boolean {
  return f.schema !== '' || f.kind === 'procedure';
}

export interface RoutineEntry {
  list: RoutineSignature[] | null;
  loading: boolean;
  /** When the last read failed (ms). */
  failedAt: number;
}

/** Whether to read it: never read, or its last read failed at least
 *  RETRY_MS ago. An answer is kept, even an empty one. */
export function shouldAskRoutine(e: RoutineEntry | undefined, now: number): boolean {
  return !e || (!e.list && !e.loading && now - e.failedAt >= RETRY_MS);
}

interface DbRoutines {
  /** The store's `live` entry they were read for. */
  live: object | undefined;
  entries: Map<string, RoutineEntry>;
  /** What was read, by routineKey: replaced on each answer (reactive). */
  signatures: Record<string, RoutineSignature[]>;
}

const dbs = shallowReactive(new Map<string, DbRoutines>());
const keyOf = (connectionId: string, database: string) => `${connectionId}\u0000${database}`;
const NONE: Record<string, RoutineSignature[]> = Object.freeze({}) as Record<string, RoutineSignature[]>;

function liveOf(connectionId: string): object | undefined {
  const live = useConnectionsStore().live[connectionId];
  return live ? toRaw(live) : undefined;
}

/** The signatures read so far for the connection as it is now and the
 *  database, by routineKey. Reactive: hosts pass it to CodeEditor's
 *  `routines`. */
export function routineSignatures(connectionId: string | null | undefined, database: string): Record<string, RoutineSignature[]> {
  if (!connectionId) return NONE;
  const d = dbs.get(keyOf(connectionId, database));
  return d && d.live === liveOf(connectionId) ? d.signatures : NONE;
}

/** Read a routine's parameters (CodeEditor's `needRoutine`), named as its
 *  catalog entry names it; only when the connection is open, and once. */
export function loadRoutineSignatures(connectionId: string | null | undefined, database: string, schema: string, name: string, kind: FunctionKind): void {
  if (!connectionId || !useConnectionsStore().isConnected(connectionId)) return;
  const live = liveOf(connectionId);
  const dk = keyOf(connectionId, database);
  let d = dbs.get(dk);
  if (!d || d.live !== live) {
    d = { live, entries: new Map(), signatures: {} };
    dbs.set(dk, d);
  }
  const k = routineKey(schema, name, kind);
  if (!shouldAskRoutine(d.entries.get(k), Date.now())) return;
  d.entries.set(k, { list: null, loading: true, failedAt: 0 });
  const routine: ObjectRef = { kind: kind === 'procedure' ? 'procedure' : 'function', schema: schema || null, name };
  const settle = (list: RoutineSignature[] | null) => {
    const cur = dbs.get(dk);
    if (!cur || cur.live !== live) return;
    cur.entries.set(k, { list, loading: false, failedAt: list ? 0 : Date.now() });
    if (list) dbs.set(dk, { ...cur, signatures: { ...cur.signatures, [k]: list } });
  };
  functionsApi.routineParameters(connectionId, database, routine).then(settle, () => settle(null));
}
