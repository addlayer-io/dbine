// The script generator's options as `generate_script` takes them
// (src-tauri/src/commands/scripts.rs). Pure: no Vue, no Tauri. Tests:
// scriptGenerator.test.mjs.

/** Where the script goes: the editor, one file, or one file per object in a folder. */
export type Destination = 'editor' | 'file' | 'folder';

export interface ScriptOptions {
  drop: boolean;
  if_exists: boolean;
  create: boolean;
  indexes: boolean;
  foreign_keys: boolean;
  definitions: boolean;
  data: boolean;
  data_limit: number | null;
}

/** The options sent: a folder takes no DROP and no data (its files run in
 *  creation order, and it's the schema only); elsewhere the data goes when
 *  some table's rows will be written (`dataEmits`), with its row limit. */
export function generateOptions(opts: ScriptOptions, destination: Destination, dataEmits: boolean, limit: number | null): ScriptOptions {
  if (destination === 'folder') return { ...opts, drop: false, data: false, data_limit: null };
  return { ...opts, data: dataEmits, data_limit: dataEmits ? limit : null };
}
