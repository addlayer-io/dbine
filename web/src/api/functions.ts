import { invoke } from '@tauri-apps/api/core';
import { readCatalog } from './functionInfo';
import type { FunctionInfo, ObjectRef, RoutineSignature } from './types';

// The functions the query editor completes (issue #97), read once per
// connection and database (src-tauri/src/commands/functions.rs). An engine
// without a catalog answers an empty list.

export const functionsApi = {
  /** `database` '' : the connection's default. */
  catalog: (connectionId: string, database: string) =>
    invoke<FunctionInfo[]>('function_catalog', { args: { connection_id: connectionId, database } }).then(readCatalog),
  /** "DataFrame SQL" notebook cells: DuckDB's functions on the app's local
   *  DuckDB, read once per app run. Empty while DuckDB isn't downloaded
   *  (asking never downloads it): ask again later. */
  localCatalog: () => invoke<FunctionInfo[]>('local_function_catalog').then(readCatalog),
  /** A user's routine's parameters, one signature per overload. `routine`
   *  names it as its catalog entry does (`schema` null when the entry's is
   *  '', `kind` 'procedure' or 'function'). An engine without them, or a
   *  driver host older than the call, answers []; nothing is kept app-side,
   *  so the caller caches. */
  routineParameters: (connectionId: string, database: string, routine: ObjectRef) =>
    invoke<RoutineSignature[]>('routine_parameters', { args: { connection_id: connectionId, database, routine } }),
};
