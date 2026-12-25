import { Channel, invoke } from '@tauri-apps/api/core';
import { t } from '../i18n';
import { tb } from '../i18n/backend';
import { withExactFamily } from './driverFamily';
import { ResultRows, type RowBatch } from './resultRows';
import type {
  AzureFirewallPlan, AzureFirewallRuleAdded, ColumnInfo, ConnectDetail, ConnectResult, ConnectionConfig, ConnectionFolder, DatabaseObjects, DbObject, DependencyReport, DependencyTarget, DriverInfo, IndexUsageReport, KeyPage, KeyScan, CachedLineage, LineageGraph, LineageScope, LineageStep, OpenedSource, LocatedSource, CrossUsers, SourceMatch, ExternalRef, MonitorSnapshot, ObjectPage, ObjectQuery, ObjectRef, Permissions, ProfiledStatement, ProfilerStarted,
  ExecuteResponse, FilteredBrowse, QueryEstimate, QueryOutcome, ResultsStatus, RunMode, StoreArgs, StoredRunMeta, RunParams, RunningTask, SavedConnection, SavedQuery, SchemaInfo, ScriptUnit, SecretBrowseListing, SecretSource, SecretSourceApproval, SecretSourceTest, SecretSourceUnlock, OnConnectApproval, OnConnectAsk, OnConnectCheck, OnConnectVar, SortKey, TaskSummary, TestResult, TxState, UpdateInfo, WhatsNew, WindowRole,
} from './types';
import type { ColumnFilter } from '../composables/gridFilter';
import type { CountResponse } from './types';
import type { MultiDbResponse } from './types';
import type { ValueSearchArgs, ValueSearchResult } from './types';

// Every backend command, in one place. Commands take one `args` object whose
// fields are snake_case (serde's default on the Rust side).

export interface CommandErrorShape {
  kind: string;
  message: string;
  /** Connect and login failures: why, when the backend could tell. */
  detail?: ConnectDetail;
  /** `secret_source_approval`: what to show and confirm. */
  approval?: SecretSourceApproval;
  /** `secret_source_unlock`: the master password to ask for. */
  unlock?: SecretSourceUnlock;
  /** `on_connect_approval`: the "On connect" setup to show and confirm. */
  on_connect?: OnConnectApproval;
  /** `on_connect_values`: the setup's variables to ask for. */
  ask?: OnConnectAsk;
  /** `ssh_proxy_command`: the alias and the exact command to confirm (never in the message). */
  proxy?: { alias: string; command: string };
  /** A tunnel whose ProxyCommand failed: what the command wrote to stderr
   *  (only here, never in the message MCP and the phone get). */
  said?: string;
}

/** An error's message in the app's language (the backend writes Spanish). */
export function errorMessage(e: unknown): string {
  if (e && typeof e === 'object' && 'message' in e) {
    const { message, said } = e as CommandErrorShape;
    const text = tb(String(message));
    return typeof said === 'string' && said ? `${text}\n${t('tunnel:proxySaid', { said })}` : text;
  }
  return tb(String(e));
}

export function errorKind(e: unknown): string | null {
  return e && typeof e === 'object' && 'kind' in e ? String((e as CommandErrorShape).kind) : null;
}

/** A connect failure's classification (firewall, timeout…), when there is one. */
export function errorDetail(e: unknown): ConnectDetail | null {
  const d = e && typeof e === 'object' && 'detail' in e ? (e as CommandErrorShape).detail : undefined;
  return d && typeof d === 'object' && typeof d.kind === 'string' ? { kind: d.kind, code: d.code ?? null, client_ip: d.client_ip ?? null, presented_pin: d.presented_pin ?? null } : null;
}

/** A project file run from a tab: its runs go to the file's timeline. */
export interface RunFile { projectId: string; path: string }
/** The project file each file tab (by its id, the run's session) has open;
 *  file tabs fill it (tabDocument), so the editor's runs carry it. */
export const runFiles = new Map<string, RunFile>();

export const api = {
  // `family_exact`: a family newer than what older apps know (Rust's
  // `family_wire`); a name this build doesn't know keeps `family`.
  listDrivers: () => invoke<DriverInfo[]>('list_drivers').then((ds) => ds.map(withExactFamily)),
  listConnections: () => invoke<SavedConnection[]>('list_connections'),
  /** The tags that mark a production connection (dbine_core::production). */
  productionTags: () => invoke<string[]>('production_tags'),
  /** Secret fields filled in the config go to the keychain; empty ones keep
   *  the stored value. */
  /** `duplicateOf`: the connection a new form was copied from ("Duplicar
   *  conexión"): its unconfirmed secret sources aren't confirmed by the copy. */
  /** `forgetTlsPin`: the user forgot the pinned certificate in the form;
   *  otherwise a config without `tls_pin` keeps the stored one. */
  saveConnection: (connection: SavedConnection, duplicateOf: string | null = null, forgetTlsPin = false) =>
    invoke<SavedConnection>('save_connection', { args: { connection, duplicate_of: duplicateOf, forget_tls_pin: forgetTlsPin } }),
  deleteConnection: (id: string) => invoke<void>('delete_connection', { args: { id } }),
  /** Trust an SSH tunnel server's key for a saved connection (docs/ssh-tunnels.md). */
  trustSshHost: (connectionId: string, fingerprint: string) =>
    invoke<void>('trust_ssh_host', { args: { connection_id: connectionId, fingerprint } }),
  /** Pin the certificate the server presented (`presented_pin` of a
   *  tls_pin_changed failure) as the connection's `tls_pin` and close its
   *  sessions: only that certificate is trusted from then on. */
  trustTlsPin: (connectionId: string, fingerprint: string) =>
    invoke<void>('trust_tls_pin', { args: { connection_id: connectionId, fingerprint } }),
  /** The user's yes to connecting with legacy TLS (1.0/1.1) after a
   *  `TLS_LEGACY_ONLY` failure: the connection keeps it (its LegacyTls
   *  option) and its sessions close. Only from that confirmation. */
  allowLegacyTls: (connectionId: string) =>
    invoke<void>('allow_legacy_tls', { args: { connection_id: connectionId } }),
  /** Resolve one field's source as the form has it; says only how long the value is. */
  testSecretSource: (connectionId: string | null, driver: string, field: string, source: SecretSource, tokens: Record<string, string>, duplicateOf: string | null = null) =>
    invoke<SecretSourceTest>('test_secret_source', { args: { connection_id: connectionId, duplicate_of: duplicateOf, driver, field, source, tokens } }),
  /** "Examinar": a source's groups and items (`path`), or an item's field
   *  names (`item`); names only. `source` may leave its item input empty. */
  browseSecretSource: (
    connectionId: string | null, driver: string, field: string, source: Record<string, unknown>, tokens: Record<string, string>,
    at: { path?: string; item?: string; query?: string } = {}, duplicateOf: string | null = null,
  ) => invoke<SecretBrowseListing>('browse_secret_source', { args: { connection_id: connectionId, duplicate_of: duplicateOf, driver, field, source, tokens, ...at } }),
  /** A master password asked for a saved connection's field: kept in memory for this run. */
  unlockSecretSource: (connectionId: string, field: string, value: string) =>
    invoke<void>('unlock_secret_source', { args: { connection_id: connectionId, field, value } }),
  /** The user confirmed a source that came from outside (the dialog showed `source`). */
  approveSecretSource: (connectionId: string | null, field: string, source: SecretSource) =>
    invoke<void>('approve_secret_source', { args: { connection_id: connectionId, field, source } }),
  /** The user confirmed an "On connect" setup (the dialog showed `text` and `vars`). */
  approveOnConnect: (connectionId: string | null, text: string, vars: Record<string, OnConnectVar>) =>
    invoke<void>('approve_on_connect', { args: { connection_id: connectionId, text, vars } }),
  /** Values typed for the setup's "ask" variables, kept in memory for the run. */
  setOnConnectValues: (connectionId: string, values: Record<string, string>) =>
    invoke<void>('set_on_connect_values', { args: { connection_id: connectionId, values } }),
  /** An "On connect" template's text with the form's inputs. */
  renderOnConnectTemplate: (driver: string, id: string, inputs: Record<string, string>, readOnly: boolean) =>
    invoke<string>('render_on_connect_template', { args: { driver, id, inputs, read_only: readOnly } }),
  /** The variables a setup text uses, and whether it reads. */
  checkOnConnect: (driver: string, text: string) =>
    invoke<OnConnectCheck>('check_on_connect', { args: { driver, text } }),
  testConnection: (config: ConnectionConfig, connectionId: string | null, duplicateOf: string | null = null) =>
    invoke<TestResult>('test_connection', { args: { config, connection_id: connectionId, duplicate_of: duplicateOf } }),
  connect: (connectionId: string, password: string | null = null) =>
    invoke<ConnectResult>('connect', { args: { connection_id: connectionId, password } }),
  disconnect: (connectionId: string) => invoke<void>('disconnect', { args: { connection_id: connectionId } }),
  /** The firewall rule "Agregar mi IP al firewall de Azure" would create; changes nothing. */
  azureFirewallPlan: (connectionId: string) =>
    invoke<AzureFirewallPlan>('azure_firewall_plan', { args: { connection_id: connectionId } }),
  /** Create it with the user's Azure CLI login (after their confirmation). */
  azureAddFirewallRule: (connectionId: string, ip: string, ruleName: string) =>
    invoke<AzureFirewallRuleAdded>('azure_sql_add_firewall_rule', { args: { connection_id: connectionId, ip, rule_name: ruleName } }),
  /** This machine's public IPv4 (api.ipify.org; only when the user asks). */
  publicIp: () => invoke<string>('public_ip'),
  /** The Azure portal's SQL servers, in the browser. */
  openAzurePortal: () => invoke<void>('open_azure_portal'),

  listFolders: () => invoke<ConnectionFolder[]>('list_folders'),
  saveFolder: (folder: ConnectionFolder) => invoke<ConnectionFolder>('save_folder', { args: { folder } }),
  deleteFolder: (id: string) => invoke<void>('delete_folder', { args: { id } }),
  moveConnection: (connectionId: string, folderId: string | null) =>
    invoke<void>('move_connection', { args: { connection_id: connectionId, folder_id: folderId } }),
  /** One explorer level (`parentId` null = top level): its connections or folders, in this order. */
  reorderExplorer: (parentId: string | null, kind: 'connection' | 'folder', ids: string[]) =>
    invoke<void>('reorder_explorer', { args: { parent_id: parentId, kind, ids } }),

  listDatabases: (connectionId: string) =>
    invoke<string[]>('list_databases', { args: { connection_id: connectionId, database: '' } }),
  listObjects: (connectionId: string, database: string) =>
    invoke<DbObject[]>('list_objects', { args: { connection_id: connectionId, database } }),
  /** A whole database's objects and, when the driver lists them, all its
   *  schemas: for what needs every object (a migration, a backup, a script).
   *  The tree reads by folder (`listObjectPage`). */
  listDatabaseObjects: (connectionId: string, database: string) =>
    invoke<DatabaseObjects>('list_database_objects', { args: { connection_id: connectionId, database } }),
  /** A database's schemas, empty ones too; null: the driver doesn't list them. */
  listSchemas: (connectionId: string, database: string) =>
    invoke<SchemaInfo[] | null>('list_schemas', { args: { connection_id: connectionId, database } }),
  /** "Buscar en la base › Datos": a value in the data of every table in
   *  scope, table by table (`value-search-progress`); cancel with
   *  `cancel_query` on `search:<search_id>`. */
  searchValues: (args: ValueSearchArgs) => invoke<ValueSearchResult>('search_values', { args }),
  /** One page of a database's objects: a tree folder, a search, a lookup.
   *  `fresh`: from the server, not a list kept a moment ago; `tree`: on the
   *  tree's own session. */
  listObjectPage: (connectionId: string, database: string, query: ObjectQuery, opts: { fresh?: boolean; tree?: boolean } = {}) =>
    invoke<ObjectPage>('list_object_page', { args: { connection_id: connectionId, database, query, fresh: !!opts.fresh, tree: !!opts.tree } }),
  /** A tree folder's first page as the explorer cache kept it, or null. */
  getCachedPage: (connectionId: string, database: string, query: ObjectQuery) =>
    invoke<DbObject[] | null>('get_cached', { args: { connection_id: connectionId, database, kind: 'page', item: '', query } }),
  /** What the explorer showed last time (the explorer cache), or null.
   *  `kind`: databases | objects | schemas | columns; `item`: the object, for columns. */
  getCached: <T>(connectionId: string, database: string, kind: 'databases' | 'objects' | 'schemas' | 'columns', item = '') =>
    invoke<T | null>('get_cached', { args: { connection_id: connectionId, database, kind, item } }),
  /** What the login may do; `database` '': the server-level actions. */
  getPermissions: (connectionId: string, database: string) =>
    invoke<Permissions>('get_permissions', { args: { connection_id: connectionId, database } }),
  scanKeys: (connectionId: string, database: string, scan: KeyScan) =>
    invoke<KeyPage>('scan_keys', { args: { connection_id: connectionId, database, scan } }),
  /** `tree`: asked by the explorer tree (read on the tree's own session). */
  getColumns: (connectionId: string, database: string, object: ObjectRef, tree = false) =>
    invoke<ColumnInfo[]>('get_columns', { args: { connection_id: connectionId, database, object, tree } }),
  /** A table's indexes and their usage; null: the driver doesn't report it. */
  getIndexUsage: (connectionId: string, database: string, object: ObjectRef, tree = false) =>
    invoke<IndexUsageReport | null>('get_index_usage', { args: { connection_id: connectionId, database, object, tree } }),
  /** The plan's "Actualizar estadísticas…": the engine's script for the tables
   *  behind these plan objects, to open in a query tab (never run here). */
  refreshStatisticsScript: (connectionId: string, objects: string[]) =>
    invoke<{ statements: string[]; warnings: string[] }>('refresh_statistics_script', { args: { connection_id: connectionId, objects } }),
  /** What depends on a table, column, view or routine ("Ver dependencias…"). */
  getDependents: (connectionId: string, database: string, target: DependencyTarget) =>
    invoke<DependencyReport>('get_dependents', { args: { connection_id: connectionId, database, target } }),
  /** What `target` itself uses: the tables a view reads, the routines a
   *  procedure calls, a table's foreign keys' tables, sources outside the
   *  database (`external`). The other direction of `getDependents`. */
  getReferences: (connectionId: string, database: string, target: DependencyTarget) =>
    invoke<DependencyReport>('get_references', { args: { connection_id: connectionId, database, target } }),
  /** What a server job's steps use: the objects of `database` they name,
   *  and those of other databases as `external`. */
  getJobReferences: (connectionId: string, database: string, jobId: string) =>
    invoke<DependencyReport>('get_job_references', { args: { connection_id: connectionId, database, job_id: jobId } }),
  /** The lineage of a whole database, a schema or a folder: every object as a
   *  node, every dependency as an edge, plus the server's jobs when asked. */
  getLineageGraph: (connectionId: string, database: string, scope: LineageScope = {}) =>
    invoke<LineageGraph>('get_lineage_graph', { args: { connection_id: connectionId, database, scope } }),
  /** One chunk of a database's lineage (see `lineageChunks.ts`): the graph so far, `next` says what to ask for. */
  getLineageChunk: (connectionId: string, database: string, scope: LineageScope, req: { step: LineageStep | null; retry?: boolean; giveUp?: boolean }) =>
    invoke<LineageGraph>('get_lineage_chunk', { args: { connection_id: connectionId, database, scope, step: req.step, retry: !!req.retry, give_up: !!req.giveUp } }),
  /** The lineage the disk cache holds for a database and scope, at once (no server call). */
  lineageGraphCached: (connectionId: string, database: string, scope: LineageScope = {}) =>
    invoke<CachedLineage>('lineage_graph_cached', { args: { connection_id: connectionId, database, scope } }),
  /** "Borrar caché del linaje": drops the stored lineage of a connection (`null`: every connection). */
  lineageCacheClear: (connectionId: string | null) =>
    invoke<void>('lineage_cache_clear', { args: { connection_id: connectionId } }),
  /** Which saved connection a source outside the database (an `ExternalRef`) is; `connectionId` is the
   *  one whose lineage shows it. */
  lineageResolveSource: (connectionId: string, source: ExternalRef) =>
    invoke<SourceMatch>('lineage_resolve_source', { args: { connection_id: connectionId, source } }),
  /** Remember (or, with null, forget) which connection a source is. */
  /** The connection for a source: the saved one, or the lineage's internal one (hidden from the explorer,
   *  read-only), made from it with the login typed; `remember` keeps the password in the keychain. */
  lineageOpenSource: (connectionId: string, source: ExternalRef, login: { username?: string | null; password?: string | null; remember?: boolean } = {}) =>
    invoke<OpenedSource>('lineage_open_source', {
      args: { connection_id: connectionId, source, username: login.username ?? null, password: login.password ?? null, remember: login.remember ?? false },
    }),
  /** The lineage's internal connections (Settings lists them). */
  lineageInternalList: () => invoke<SavedConnection[]>('lineage_internal_list'),
  /** "Olvidar": the connection and its remembered password. */
  lineageInternalForget: (id: string) => invoke<null>('lineage_internal_forget', { args: { id } }),
  /** "Agregar al explorador": it becomes a saved connection (same id, read-only). */
  lineageInternalPromote: (id: string) => invoke<SavedConnection>('lineage_internal_promote', { args: { id } }),
  lineageLinkSource: (signature: string, connectionId: string | null) =>
    invoke<null>('lineage_link_source', { args: { signature, connection_id: connectionId } }),
  /** Where the source's table is in `connectionId`: its database and the object found there. */
  lineageLocateSource: (connectionId: string, source: ExternalRef) =>
    invoke<LocatedSource | null>('lineage_locate_source', { args: { connection_id: connectionId, source } }),
  /** Who reads `object` from other connections (the Power BI tables fed by it). */
  getCrossUsers: (connectionId: string, database: string, object: ObjectRef, refresh = false) =>
    invoke<CrossUsers>('get_cross_users', { args: { connection_id: connectionId, database, object, refresh } }),
  getDefinition: (connectionId: string, database: string, object: ObjectRef) =>
    invoke<string>('get_definition', { args: { connection_id: connectionId, database, object } }),
  browseQuery: (connectionId: string, database: string, object: ObjectRef, limit: number) =>
    invoke<string>('browse_query', { args: { connection_id: connectionId, database, object, limit } }),
  /** The browse query with the data grid's column filters and sort. */
  filteredBrowseQuery: (a: { connectionId: string; database: string; object: ObjectRef; limit: number; filters: ColumnFilter[]; sort: SortKey[] }) =>
    invoke<FilteredBrowse>('filtered_browse_query', {
      args: { connection_id: a.connectionId, database: a.database, object: a.object, limit: a.limit, filters: a.filters, sort: a.sort },
    }),

  executeQuery: async (a: {
    sessionId: string; connectionId: string; database: string; sql: string;
    maxRows?: number; queryId?: string | null; plan?: 'none' | 'estimated' | 'actual';
    /** Keep it in the history (runs from the editor). */
    record?: boolean;
    /** 'auto' from the editor: statement by statement when the driver
     *  allows, progress events, the destructive check, transaction state. */
    mode?: RunMode;
    /** 'unit': how many times it runs (its `GO N`). */
    repeat?: number;
    /** Go on after a failed statement; omitted: the engine's default. */
    continueOnError?: boolean | null;
    /** The user confirmed the `needs_confirmation` statements. */
    confirmedUnsafe?: boolean;
    /** Ask before any statement that changes data or structure: the editor
     *  on a production database (docs/script-execution.md). */
    confirmChanges?: boolean;
    /** The tab's transactions: false = manual. Omitted: unchanged. */
    autocommit?: boolean | null;
    /** The project file being run (its timeline); omitted: the one open in
     *  the session's tab, if any (`runFiles`). */
    file?: RunFile | null;
    /** A notebook cell: `sql` uses these parameters as `{{name}}`; the
     *  backend binds each value or writes it as the engine's literal. */
    params?: RunParams | null;
    /** An editor run whose outcome also goes to the results store. */
    store?: StoreArgs | null;
    /** Where the rows arrive while it runs (the editor shows each
     *  statement's as it ends); by default they're only put back into the
     *  answer. */
    rows?: ResultRows;
    /** The query editor's interactive run: each read stops at the first
     *  row past `maxRows` ("5.000+", counted on click). Every other caller
     *  leaves it out: exports, charts and notebooks read whole results. */
    stopAtCap?: boolean;
  }) => {
    const file = a.file ?? (a.record ? runFiles.get(a.sessionId) : undefined) ?? null;
    // The rows come through a channel, never in an event or the response
    // (src-tauri/src/commands/query_rows.rs).
    const rows = a.rows ?? new ResultRows();
    let channel: Channel<RowBatch> | null = null;
    try {
      channel = new Channel<RowBatch>((m) => rows.add(m));
    } catch { /* outside Tauri: the response carries them */ }
    const o = await invoke<ExecuteResponse>('execute_query', {
      rows: channel,
      args: {
        session_id: a.sessionId, connection_id: a.connectionId, database: a.database,
        sql: a.sql, max_rows: a.maxRows ?? null, query_id: a.queryId ?? null, plan: a.plan ?? 'none',
        record: a.record ?? false, mode: a.mode ?? 'whole', continue_on_error: a.continueOnError ?? null,
        confirmed_unsafe: a.confirmedUnsafe ?? false, confirm_changes: a.confirmChanges ?? false, autocommit: a.autocommit ?? null,
        project_id: file?.projectId ?? null, file_path: file?.path ?? null, params: a.params ?? null,
        store: a.store ?? null, stop_at_cap: a.stopAtCap ?? false, repeat: a.repeat ?? null,
      },
    });
    if (o.row_batches) {
      await rows.complete(o.row_batches);
      rows.fill(o.results);
    }
    return o;
  },
  /** How long `sql` is expected to take, statement by statement, from
   *  DBine's own history of this connection and database (never contacts the
   *  server): the editor's estimate before running. */
  queryEstimate: (a: { connectionId: string; database: string; sql: string }) =>
    invoke<QueryEstimate>('query_estimate', { connectionId: a.connectionId, database: a.database, sql: a.sql }),
  /** The script cut as the engine's tool would. `statements`: statement by
   *  statement even inside T-SQL batches (run the statement at the cursor). */
  splitScript: (a: { connectionId?: string; driver?: string; sql: string; statements?: boolean }) =>
    invoke<ScriptUnit[]>('split_script', {
      args: { connection_id: a.connectionId ?? null, driver: a.driver ?? null, sql: a.sql, statements: a.statements ?? false },
    }),
  setTabAutocommit: (sessionId: string, connectionId: string, database: string, autocommit: boolean) =>
    invoke<TxState | null>('set_tab_autocommit', { args: { session_id: sessionId, connection_id: connectionId, database, autocommit } }),
  commitTab: (sessionId: string) => invoke<TxState | null>('commit_tab', { args: { session_id: sessionId } }),
  rollbackTab: (sessionId: string) => invoke<TxState | null>('rollback_tab', { args: { session_id: sessionId } }),
  tabTransactionState: (sessionId: string) => invoke<TxState | null>('tab_transaction_state', { args: { session_id: sessionId } }),
  cancelQuery: (sessionId: string) => invoke<void>('cancel_query', { args: { session_id: sessionId } }),
  /** Count a result that stopped at the display cap ("5.000+"), on the tab's
   *  session; reads only. `cancelQuery` on the tab cancels it, and so does
   *  the tab's next run. The total also reaches the stored run and the
   *  history entry, when given. */
  countResult: (a: {
    sessionId: string; connectionId: string; database: string; sql: string;
    statement: number | null; set: number; columns: string[];
    storeRun?: string | null; resultIndex?: number | null; historyId?: number | null; shownTotal?: number | null;
  }) =>
    invoke<CountResponse>('count_result', {
      args: {
        session_id: a.sessionId, connection_id: a.connectionId, database: a.database, sql: a.sql,
        statement: a.statement, set: a.set, columns: a.columns, store_run: a.storeRun ?? null,
        result_index: a.resultIndex ?? null, history_id: a.historyId ?? null, shown_total: a.shownTotal ?? null,
      },
    }),
  closeSession: (sessionId: string) => invoke<void>('close_session', { args: { session_id: sessionId } }),

  listQueries: (connectionId: string, database: string) =>
    invoke<SavedQuery[]>('list_queries', { args: { connection_id: connectionId, database } }),
  getQuery: (id: string) => invoke<SavedQuery>('get_query', { args: { id } }),
  /** `checkpoint`: always keep the text as a version (an explicit save);
   *  otherwise at most one a minute while typing. */
  /** `generated`: the query DBine writes for an opened data file. `kept_connection`: this save kept an opened file's connection. */
  saveQuery: (query: SavedQuery, checkpoint = false, generated = false) =>
    invoke<SavedQuery & { kept_connection?: string }>('save_query', { args: { query, checkpoint, generated } }),
  deleteQuery: (id: string) => invoke<void>('delete_query', { args: { id } }),

  getLogDir: () => invoke<string | null>('get_log_dir'),

  monitorSnapshot: (connectionId: string) =>
    invoke<MonitorSnapshot>('monitor_snapshot', { args: { connection_id: connectionId } }),

  profilerStart: (profilerId: string, connectionId: string, database: string) =>
    invoke<ProfilerStarted>('profiler_start', { args: { profiler_id: profilerId, connection_id: connectionId, database } }),
  profilerPoll: (profilerId: string) => invoke<ProfiledStatement[]>('profiler_poll', { args: { profiler_id: profilerId } }),
  profilerStop: (profilerId: string) => invoke<void>('profiler_stop', { args: { profiler_id: profilerId } }),
  /** Look for a newer release (the updater manifest, else GitHub's latest
   *  release). The calling window becomes the update's owner. `lang` is the
   *  UI language: outside English the notes come translated when they can.
   *  `periodic`: the timer's check, throttled across windows by the backend. */
  checkForUpdate: (manual = false, lang?: string, periodic = false) =>
    invoke<UpdateInfo>('check_for_update', { args: { manual, lang, periodic } }),
  /** The downloaded update waiting for a restart, if any (the status bar). */
  updateState: () => invoke<UpdateInfo | null>('update_state'),
  /** The changelog sections since `since` (the version that ran before), or
   *  null when there's nothing to show. */
  whatsNew: (since: string, lang?: string) => invoke<WhatsNew | null>('whats_new', { args: { since, lang } }),
  /** Download and verify the update found; progress comes as `update-progress`. */
  updateDownload: () => invoke<void>('update_download', { args: {} }),
  /** Stop a running download (the download answers `cancelled`). */
  updateCancel: () => invoke<void>('update_cancel'),
  /** Install the downloaded update and relaunch. Only through the quit guard
   *  (`requestUpdateRestart` in quitGuard.ts). */
  updateInstallAndRestart: () => invoke<void>('update_install_and_restart'),
  /** Open a release page of DBine in the browser (other URLs are refused). */
  openReleasePage: (url: string) => invoke<void>('open_release_page', { args: { url } }),

  // The results store (docs/results-store.md): editor results kept on disk,
  // encrypted. Each answers as an empty store when there's none.
  resultsStatus: () => invoke<ResultsStatus>('results_status'),
  /** A restored editor's stored runs, oldest first (without their rows). */
  resultsRuns: (tabId: string) => invoke<StoredRunMeta[]>('results_runs', { args: { tab_id: tabId } }),
  resultsOutcome: (id: string) => invoke<QueryOutcome | null>('results_outcome', { args: { id } }),
  /** An outcome the editor put together or changed (several databases, saved edits). */
  resultsSave: (store: StoreArgs, outcome: QueryOutcome) =>
    invoke<{ stored: boolean } | null>('results_save', { args: { ...store, outcome } }),
  /** A paused editor's run: written as it is in memory and kept from the space cap. */
  resultsHold: (store: StoreArgs, outcome: QueryOutcome) => invoke<boolean>('results_hold', { args: { ...store, outcome } }),
  resultsRelease: (ids: string[]) => invoke<void>('results_release', { args: { ids } }),
  resultsPin: (id: string, pinned: boolean) => invoke<void>('results_pin', { args: { id, pinned } }),
  resultsDelete: (ids: string[]) => invoke<void>('results_delete', { args: { ids } }),
  resultsDeleteTab: (tabId: string) => invoke<void>('results_delete_tab', { args: { tab_id: tabId } }),
  /** At start: the results of the tabs not restored go. */
  resultsKeepTabs: (tabIds: string[]) => invoke<void>('results_keep_tabs', { args: { tab_ids: tabIds } }),
  resultsClear: () => invoke<void>('results_clear'),
};

// Windows: several windows share one backend (src-tauri/src/windows.rs).
export const windowApi = {
  /** Opens a new, empty window; returns its label. */
  newWindow: () => invoke<string>('window_new'),
  /** Who the calling window is. */
  role: () => invoke<WindowRole>('window_role'),
  /** Closes the calling window (not the app), saving its geometry first. */
  close: () => invoke<void>('window_close'),
  /** This window's running tasks: the whole list, each time it changes. */
  reportTasks: (tasks: TaskSummary[]) => invoke<void>('tasks_report', { args: { tasks } }),
  /** Every window's running tasks (quitting asks once about all of them). */
  runningTasksAll: () => invoke<RunningTask[]>('tasks_running_all'),
  /** Asks every window to cancel its tasks ("tasks-cancel-all"). */
  cancelAllBroadcast: () => invoke<void>('tasks_cancel_all_broadcast'),
  /** True only for the first window to ask in this run: it does the
   *  once-per-run work (update check, app-start telemetry). */
  claimStartup: () => invoke<boolean>('app_claim_startup'),

};

// "Ejecutar en varias bases…": the editor's script on several databases of a
// connection (src-tauri/src/commands/multi_db.rs). Progress comes as
// `multi-db-progress`, one event per database.
export const multiDbApi = {
  run: (a: {
    runId: string; connectionId: string; databases: string[]; sql: string;
    maxRows?: number; continueOnError?: boolean | null; confirmedWrite?: boolean;
    /** Only check whether it needs confirming; nothing runs. */
    checkOnly?: boolean;
  }) =>
    invoke<MultiDbResponse>('run_multi_db', {
      args: {
        run_id: a.runId, connection_id: a.connectionId, databases: a.databases, sql: a.sql,
        max_rows: a.maxRows ?? null, continue_on_error: a.continueOnError ?? null, confirmed_write: a.confirmedWrite ?? false, check_only: a.checkOnly ?? false,
      },
    }),
  /** No new database starts; the running ones are interrupted. */
  cancel: (runId: string) => invoke<void>('cancel_multi_db', { args: { run_id: runId } }),
};
