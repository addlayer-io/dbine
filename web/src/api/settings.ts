import { invoke } from '@tauri-apps/api/core';
import { sealedApi } from './sealed';
import { serialUpdate } from '../composables/serialUpdate';

// "Comparar configuración" (docs/config-compare.md): a server's settings,
// extensions and version (`Session::server_settings`) and the script that
// makes one server like another (`Driver::settings_script`). Snapshots are
// kept in the sealed store, never in localStorage.

/** `Setting::scope`. */
export type SettingScope = 'server' | 'database' | string;

export interface Setting {
  scope: SettingScope;
  category?: string | null;
  name: string;
  /** Absent when sealed (then `hash`) or when the engine gives none. */
  value?: string | null;
  /** SHA-256 of a secret value: compared, never shown. */
  hash?: string | null;
  unit?: string | null;
  /** `bool`, `integer`, `real`, `enum`, `string` or `list`. */
  kind?: string | null;
  default?: string | null;
  source?: string | null;
  description?: string | null;
  restart?: boolean | null;
  pending_restart?: boolean;
  read_only?: boolean;
  host_specific?: boolean;
}

export interface Extension {
  scope: SettingScope;
  name: string;
  version?: string | null;
  kind: string;
  status?: string | null;
}

export interface ServerSettings {
  version: string;
  edition?: string | null;
  settings: Setting[];
  extensions: Extension[];
  notes: string[];
}

export interface SettingChange {
  scope: SettingScope;
  name: string;
  /** `null`: back to the engine's default. */
  value: string | null;
  unit?: string | null;
  restart?: boolean | null;
}

export type ExtensionAction = 'install' | 'update' | 'remove';

export interface ExtensionChange {
  scope: SettingScope;
  name: string;
  kind: string;
  version: string | null;
  action: ExtensionAction;
}

export interface SettingsChanges {
  database: string | null;
  settings: SettingChange[];
  extensions: ExtensionChange[];
}

/** A saved configuration ("Guardar snapshot"), kept encrypted. */
export interface ConfigSnapshot {
  id: string;
  /** The name the user gave it. */
  name: string;
  /** RFC 3339. */
  taken_at: string;
  /** The connection it was taken from: the backend never keeps one of a
   *  company's (`ent-…`), which goes when its access ends. */
  connection_id?: string;
  /** The connection's name and engine when it was taken. */
  connection: string;
  driver: string;
  database: string;
  settings: ServerSettings;
}

export const settingsApi = {
  read: (connectionId: string, database: string) =>
    invoke<ServerSettings>('server_settings', { args: { connection_id: connectionId, database } }),
  /** The target's statements; opened in a query tab, never run here. */
  script: (connectionId: string, changes: SettingsChanges) =>
    invoke<{ statements: string[]; warnings: string[] }>('settings_script', { args: { connection_id: connectionId, changes } }),
};

/** The saved snapshots, newest first. `available: false`: no vault, nothing
 *  is kept. */
export async function loadSnapshots(): Promise<{ available: boolean; list: ConfigSnapshot[] }> {
  const r = await sealedApi.get('config_snapshots');
  if (!r.available || !r.value) return { available: r.available, list: [] };
  try {
    const list = JSON.parse(r.value) as ConfigSnapshot[];
    return { available: true, list: Array.isArray(list) ? list : [] };
  } catch {
    return { available: true, list: [] };
  }
}

/** Keeps `list` (the whole set). `false`: no vault, nothing written. */
export function saveSnapshots(list: ConfigSnapshot[]): Promise<boolean> {
  return sealedApi.set('config_snapshots', JSON.stringify(list));
}

/** Changes the saved snapshots: reads the store now, applies `change` and
 *  writes the result, one change at a time, so a snapshot another tab just
 *  saved or deleted isn't undone. `null`: no vault, nothing written. */
export const updateSnapshots = serialUpdate<ConfigSnapshot[]>(
  async () => {
    const r = await loadSnapshots();
    return r.available ? r.list : null;
  },
  saveSnapshots,
);
