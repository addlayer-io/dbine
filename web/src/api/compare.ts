import { invoke } from '@tauri-apps/api/core';
import i18next from 'i18next';
import { t } from '../i18n';
import type { Asker } from './aiTask';
import type { TableSchema } from './schema-types';

// "Comparar esquemas" (src-tauri/src/commands/compare.rs,
// crates/dbine-schema/src/compare.rs, crates/dbine-driver/src/alter.rs).

export interface CodeObject { kind: string; schema: string | null; name: string; definition: string }
/** What a side covers (crates/dbine-schema/src/scope.rs): what lies outside
 *  either side's scope is neither added nor removed. */
export interface ObjectKey { schema: string | null; kind: string; name: string }
export interface Scope { schemas: 'all' | string[]; kinds: 'all' | string[]; objects: 'all' | ObjectKey[] }
export interface DbModel { driver: string; tables: TableSchema[]; objects: CodeObject[]; scope?: Scope | null }
export interface Loaded extends DbModel { warnings: string[] }

// The sides besides a live database (src-tauri/src/commands/compare_sources.rs).
export type SideSpec =
  | { type: 'live'; connection_id: string; database: string; schemas: string[] }
  | { type: 'snapshot'; path: string }
  | { type: 'folder'; path: string }
  | { type: 'git'; project_id: string; rev: string; path: string };
export type SideKind = 'live' | 'snapshot' | 'folder' | 'git';
export interface SideOrigin {
  kind: SideKind;
  label: string;
  driver: string;
  database: string;
  path?: string | null;
  /** A git side's full commit hash. */
  commit?: string | null;
  taken_at?: string | null;
  app_version?: string | null;
  engine_version?: string | null;
  managed: boolean;
}
export interface SideLoaded extends DbModel { warnings: string[]; origin: SideOrigin }
export type SnapshotSource =
  | { from: 'live'; connection_id: string; database: string; schemas: string[] }
  | { from: 'model'; model: DbModel; database: string; engine_version: string | null; scope: Scope | null; managed: boolean };
export interface SnapshotSaved { path: string; tables: number; objects: number; warnings: string[] }
export interface ReportArgs {
  path: string;
  format: 'html' | 'markdown';
  left: DbModel;
  right: DbModel;
  left_origin: SideOrigin;
  right_origin: SideOrigin;
  options: CompareOptions;
  warnings: string[];
  labels: Record<string, string>;
}
export interface ReportWritten { path: string; added: number; removed: number; changed: number }

/** A statement of a production sync to confirm: its position, leading keyword and whether it destroys something. */
export interface SyncConfirmItem { index: number; keyword: string; destructive: boolean }
export interface SyncRunResult { done: number; failed: [number, string] | null; rolled_back?: boolean; needs_confirmation?: SyncConfirmItem[] }
export interface SyncRunOptions {
  atomic?: boolean;
  /** The user confirmed a production run. */
  confirmProduction?: boolean;
  /** The UI's verdict that the database is production (`isProdConnection`: tags or a project environment). */
  production?: boolean;
}

export interface CompareOptions { ignore_case: boolean; ignore_schema: boolean; ignore_comments: boolean }
export type Status = 'equal' | 'changed' | 'only_left' | 'only_right';

export interface ItemDiff {
  name: string;
  left: number | null;
  right: number | null;
  status: Status;
  /** type, nullable, default, auto_increment, comment, columns, unique, kind, filter, on_delete, on_update */
  fields: string[];
}
export interface TableDiff {
  key: string;
  left: number | null;
  right: number | null;
  status: Status;
  columns: ItemDiff[];
  indexes: ItemDiff[];
  foreign_keys: ItemDiff[];
  checks: ItemDiff[];
  primary_key: Status;
  fields: string[];
}
export interface ObjectDiff { kind: string; key: string; left: number | null; right: number | null; status: Status }
/** A column or table on one side only that's probably the other side's under
 *  another name (crates/dbine-schema/src/renames.rs). `table` is the table's
 *  key; for a table, the left one's. `by`: shape, name, columns or ai. */
export interface RenameHint { kind: 'column' | 'table'; table: string; left: string; right: string; by: 'shape' | 'name' | 'columns' | 'ai' }
export interface CompareResult { tables: TableDiff[]; objects: ObjectDiff[]; renames: RenameHint[] }

export type TableChange =
  | { op: 'create'; table: TableSchema }
  | { op: 'drop'; table: TableSchema }
  | { op: 'alter'; old: TableSchema; new: TableSchema };
export type ObjectChange = { op: 'create' | 'drop' | 'replace'; object: CodeObject };
export interface SyncScript { statements: string[]; warnings: string[] }

export const compareApi = {
  load: (connectionId: string, database: string) =>
    invoke<Loaded>('schema_compare_load', { args: { connection_id: connectionId, database, schemas: [] } }),
  compare: (left: DbModel, right: DbModel, options: CompareOptions) =>
    invoke<CompareResult>('schema_compare', { args: { left, right, options } }),
  /** One side: a live database, a snapshot, a scripts folder or either at a git revision. */
  loadSide: (side: SideSpec) => invoke<SideLoaded>('schema_compare_load_side', { args: { side } }),
  /** Saves a schema snapshot (`*.dbine-schema.json`): schema only, never data. */
  snapshotSave: (path: string, source: SnapshotSource) =>
    invoke<SnapshotSaved>('schema_snapshot_save', { args: { path, source } }),
  /** The differences as a self-contained HTML page or Markdown. */
  report: (args: ReportArgs) => invoke<ReportWritten>('schema_compare_report', { args }),
  /** Renames the structure can't tell, asked of the AI: names and types only.
   *  `connections`: the two sides' connections (the company's AI policy is checked on them).
   *  `companySnapshot`: a side is a file taken from one of the company's connections;
   *  `fileSide`: a side is a file at all (while a signed-in profile forbids the AI, it counts as the company's). */
  aiRenames: (left: DbModel, right: DbModel, options: CompareOptions, asker: Asker, connections: string[], companySnapshot = false, fileSide = false) =>
    invoke<RenameHint[]>('schema_compare_ai_renames', {
      args: { left, right, options, asker, connections, company_snapshot: companySnapshot, file_side: fileSide },
    }),
  convert: (fromDriver: string, toDriver: string, tables: TableSchema[], targetSchema: string | null) =>
    invoke<{ tables: TableSchema[]; warnings: string[] }>('schema_compare_convert', {
      args: { from_driver: fromDriver, to_driver: toDriver, tables, target_schema: targetSchema },
    }),
  /** `views`: the target's views as they'll be (the ones over reshaped tables are made again). */
  script: (connectionId: string, tables: TableChange[], objects: ObjectChange[], views: CodeObject[]) =>
    invoke<SyncScript>('schema_sync_script', { args: { connection_id: connectionId, tables, objects, views } }),
  /** On production, without `confirmProduction`, nothing runs: the answer's
   *  `needs_confirmation` lists the statements to confirm (src-tauri commands/compare.rs `production_gate`). */
  run: (connectionId: string, database: string, statements: string[], runId: string, opts: SyncRunOptions = {}) =>
    invoke<SyncRunResult>('schema_sync_run', {
      args: {
        connection_id: connectionId, database, statements, run_id: runId,
        atomic: opts.atomic ?? false, confirm_production: opts.confirmProduction ?? false, production: opts.production ?? false,
      },
    }),
};

/** `compare:report.*` in the current language, flattened (`kind.git`), for
 *  the exported report. The key list comes from the Spanish file. */
export function reportLabels(): Record<string, string> {
  const out: Record<string, string> = {};
  const walk = (node: unknown, prefix: string) => {
    if (typeof node === 'string') out[prefix] = t(`compare:report.${prefix}`);
    else if (node && typeof node === 'object') for (const [k, v] of Object.entries(node)) walk(v, prefix ? `${prefix}.${k}` : k);
  };
  walk((i18next.getResourceBundle('es', 'compare') as { report?: unknown } | undefined)?.report, '');
  return out;
}
