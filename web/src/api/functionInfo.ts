import type { FunctionInfo } from './types';

/** A function catalog as the app uses it. A procedure travels as kind
 *  `command` with `procedure: true` (crates/dbine-driver/src/functions.rs
 *  `FunctionInfoWire`: an app older than procedures reads that kind, and no
 *  SQL editor offers a command); here it is kind `procedure` again. A list
 *  without procedures comes back as it is. */
export function readCatalog(list: FunctionInfo[]): FunctionInfo[] {
  if (!list.some((f) => f.procedure)) return list;
  return list.map((f) => (f.procedure ? { ...f, kind: 'procedure' } : f));
}
