import { labelMap } from '../composables/i18nLabels';

// Mirrors of the Rust types (crates/dbine-driver/src/{info,config,model}.rs,
// crates/dbine-core/src/state.rs). Serde keeps Rust's snake_case names.

export type Family =
  | 'relational' | 'analytical' | 'document' | 'key_value'
  | 'wide_column' | 'search' | 'vector' | 'time_series' | 'streaming' | 'graph';

/** `unknown`: a language a newer driver declares that this app doesn't
 *  know (Rust's `#[serde(other)]`); the editor treats it as plain text. */
export type Language = 'sql' | 'cql' | 'json' | 'redis' | 'flux' | 'cypher' | 'dax' | 'graphql' | 'unknown';

/** What a function catalog entry is (crates/dbine-driver/src/functions.rs):
 *  where the editor offers it and what picking it inserts. */
export type FunctionKind = 'scalar' | 'aggregate' | 'window' | 'table' | 'operator' | 'command' | 'procedure'
  /** A kind from a driver newer than this app: never offered. */
  | 'unknown';

/** One entry of an engine's function catalog, for completion. Overloads are
 *  separate entries with the same name. */
export interface FunctionInfo {
  name: string;
  kind: FunctionKind;
  /** As the engine documents them, with their parentheses; '' : nothing to show. */
  args: string;
  /** The result type; '' : unknown. */
  returns: string;
  /** What the server says about it, as it says it; '' for static catalogs. */
  description: string;
  /** The schema, package or namespace it lives in when it isn't a built-in
   *  reached by its bare name (a user's function in `sales`, Flux's
   *  `strings`); '' otherwise. */
  schema: string;
  /** The editor language the entry belongs to when it isn't the driver's
   *  own: 'sql' for the SQL lines of a JSON console (Elasticsearch,
   *  OpenSearch, Solr); '' for the driver's language. */
  language?: string;
  /** On the wire only: a procedure travels as kind 'command' with this set
   *  (older apps read that kind); api/functionInfo.ts readCatalog turns it
   *  back into kind 'procedure'. */
  procedure?: boolean;
}

/** How a routine's parameter passes its value
 *  (crates/dbine-driver/src/functions.rs). */
export type ParamMode = 'in' | 'out' | 'in_out' | 'variadic';

/** One parameter of a user's routine, as the engine's catalog gives it. */
export interface RoutineParameter {
  /** As the engine writes it: `p_mes`, `@mes`; '' : unnamed. */
  name: string;
  /** As the engine writes it; '' : the catalog doesn't say. */
  data_type: string;
  mode: ParamMode;
  /** The caller may leave it out (the routine declares a default). */
  has_default: boolean;
}

/** One overload of a routine (`routine_parameters`). */
export interface RoutineSignature {
  params: RoutineParameter[];
  /** The result type; '' for a procedure or when the catalog doesn't say. */
  returns: string;
}

export type FieldKind =
  | { type: 'text' } | { type: 'number' } | { type: 'password' } | { type: 'bool' }
  | { type: 'file' } | { type: 'textarea' }
  | { type: 'select'; options: [string, string][] };

export interface Field {
  key: string;
  label: string;
  kind: FieldKind;
  required: boolean;
  secret: boolean;
  placeholder: string;
  default: string;
  help: string;
  /** The connection form's tab (absent: general). */
  section?: 'general' | 'ssl' | 'advanced';
  /** Shown (and saved) only when field `key` has one of `values`. */
  when?: { key: string; values: string[] } | null;
  /** Its group in a long form (a tab of "Nueva base de datos"); '' : the first. */
  group?: string;
  /** Its part in the engine's TLS settings (dbine_driver::TlsRole); absent: none. */
  tls?: TlsRole | null;
  /** What a saved connection without this option behaves as, by its legacy
   *  (encrypt, trust_server_certificate): [ff, ft, tf, tt]; '' : not set. */
  legacy?: [string, string, string, string] | null;
  /** A `file` field whose picker chooses a folder (absent: a file). */
  directory?: boolean;
}

/** How sure a TLS setting is about the server (dbine_driver::TlsLevel). */
export type TlsLevel = 'off' | 'optional' | 'unverified' | 'verify_ca' | 'verify_full';

/** The part a field plays in the engine's TLS settings (dbine_driver::TlsRole). */
export type TlsRole =
  | { role: 'mode'; levels: [string, TlsLevel][] }
  /** A verification select: each value with the highest level it allows; it caps the mode's. */
  | { role: 'verify'; levels: [string, TlsLevel][] }
  | { role: 'skip_verify'; inverted?: boolean }
  /** inverted: "false" skips the host-name check (absent: false). */
  | { role: 'skip_hostname'; inverted?: boolean }
  /** required_at: the levels that can't verify without it (absent: none). */
  | { role: 'ca_file'; required_at?: TlsLevel[] }
  | { role: 'server_name' };

/** How a driver's connections are encrypted (dbine_driver::TlsSupport). */
export type TlsSupport = 'configurable' | 'forced' | 'in_url' | 'none' | 'not_applicable' | 'unknown';

/** One read-only fact of a database's properties. */
export interface PropertyInfo {
  /** Its tab ('' : General). */
  group: string;
  label: string;
  value: string;
}

/** "Propiedades" of a database: editable fields and their current values,
 *  facts, the server's suggestions and warnings for disruptive changes. */
export interface DatabaseProperties {
  fields: Field[];
  values: Record<string, string>;
  info: PropertyInfo[];
  choices: FieldChoices[];
  /** Field key → what changing it does (kicks sessions, takes it offline…). */
  warnings: Record<string, string>;
}

/** A server's suggestions for a field (its collations, default paths…). */
export interface FieldChoices {
  key: string;
  /** What the server uses when the field is left empty. */
  default: string | null;
  values: string[];
}

export interface ObjectKindInfo {
  id: string;
  label: string;
  has_columns: boolean;
  browsable: boolean;
  has_definition: boolean;
  /** Its definition is DDL the engine generates (a SQL table's): a code search leaves it out unless asked for by kind. */
  generated_definition?: boolean;
}

export interface DriverInfo {
  id: string;
  name: string;
  family: Family;
  /** The real family when `family` is the one older apps know it by
   *  (crates/dbine-driver/src/info.rs, `family_wire`); `listDrivers` folds
   *  it into `family`. */
  family_exact?: Family;
  language: Language;
  dialect: string;
  default_port: number;
  fields: Field[];
  databases_label: string;
  has_schemas: boolean;
  object_kinds: ObjectKindInfo[];
  /** How its connections are encrypted (absent in older drivers: 'configurable'). */
  tls?: TlsSupport;
  /** The port it listens on for TLS when it isn't `default_port`; null: the same. */
  tls_port?: number | null;
  /** Help on the query syntax (plain text), empty when there's none. */
  query_help: string;
  /** Offers estimated / actual execution plans. */
  supports_explain: boolean;
  /** "Comparar esquemas" can apply changes to it. */
  supports_schema_sync: boolean;
  /** The kinds of objects "Comparar esquemas" applies changes to, when
   *  they differ by kind (Redis: its search indexes, not its keys); absent
   *  or null: `supports_schema_sync` for every kind. */
  schema_sync_kinds?: string[] | null;
  /** Users and permissions (docs/users-and-permissions.md); null: not offered. */
  security?: SecuritySpec | null;
  /** The engine's own backups (docs/backups.md); null: only DBine's copies. */
  backup?: BackupSpec | null;
  /** "Nuevo esquema…" / "Borrar esquema…"; null: not offered. */
  schema_spec?: SchemaSpec | null;
  /** "Nueva base de datos"'s advanced options; empty: just the name. */
  create_database_fields?: Field[];
  /** Its sessions implement the profiler ("Profiler" on its databases). */
  supports_profiler: boolean;
  /** Databases of keys, searched on the server a page at a time (Redis, etcd). */
  key_search: KeySearch | null;
  capabilities: import('./schema-types').Capabilities;
  /** The table designer ("Nueva tabla", "Nueva colección"…), if any. */
  designer: import('./schema-types').DesignerSpec | null;
  /** Starting scripts for the other kinds of objects. */
  create_templates: import('./schema-types').CreateTemplate[];
  /** Between objects of a generated script (GO, /…). */
  script_separator: string;
  /** How the editor runs a script (`Driver::script_mode`); absent: 'whole'. */
  script_mode?: ScriptMode;
  /** The engine's own tool defaults for a script (`Driver::script_defaults`). */
  script_defaults?: ScriptDefaults;
  /** The editor offers the Auto/Manual transactions toggle. */
  supports_manual_transactions?: boolean;
  /** A table's indexes with their usage (`Session::index_usage`). */
  supports_index_usage?: boolean;
  /** Its sessions read one cell whole by the row's key (`Session::cell_value`). */
  supports_cell_value?: boolean;
  /** Its change scripts write a whole `0x…` value into a binary column as bytes (`Driver::writes_binary_hex`). */
  writes_binary_hex?: boolean;
  /** Queries read other databases as `db.table` (`Driver::cross_database`):
   *  the editor completes their tables and columns. */
  cross_database?: boolean;
  /** "Ver dependencias…" (`Session::dependents`). */
  supports_dependencies?: boolean;
  /** "Deshabilitar / Habilitar índice" (`Driver::index_toggle_script`). */
  supports_index_toggle?: boolean;
  /** The plan's "Actualizar estadísticas…" (`Driver::refresh_statistics_script`). */
  supports_refresh_statistics?: boolean;
  /** "Comparar configuración"'s "Generar script para igualar…" (`Driver::settings_script`). */
  supports_settings_script?: boolean;
  /** "Renombrar…" (`Driver::rename_spec`); absent or null: not offered. */
  rename?: RenameSpec | null;
  /** "Asignar login…" in Users and permissions (`Driver::supports_map_login`). */
  supports_map_login?: boolean;
  /** The engine keys each row by its vector (Ahnlich): a vector primary key
   *  finds the row by its float32 numbers, so the grid edits and deletes by
   *  it (dbine-schema's `Dialect::vector_is_key`). */
  vector_is_key?: boolean;
  /** The vector search ("Buscar similares", the search panel;
   *  `Driver::vector_search_spec`); absent or null: not offered. */
  vector_search?: VectorSearchSpec | null;
  /** Which objects only take new rows (`Driver::append_only`): `all`, every
   *  object; `except_tables`, all but tables (ksqlDB's streams). Absent or
   *  `no`: every object updates. The import doesn't offer update / upsert
   *  there (importMatch.ts `appendOnly`). */
  append_only?: 'no' | 'all' | 'except_tables';
  /** The "On connect" section's templates; absent or null: the engine keeps
   *  no session, so it has no setup (docs/connections.md#on-connect). */
  on_connect?: OnConnectTemplate[] | null;
}

/** How a hybrid search merges its keyword and vector rankings. */
export type Fusion = 'rrf' | 'weighted';

/** What a driver's vector search can do (`dbine_driver::VectorSearchSpec`);
 *  dense vectors always. */
export interface VectorSearchSpec {
  sparse: boolean;
  /** The engine turns text into the query vector itself. */
  server_text: boolean;
  /** Hybrid search's fusions; empty: no hybrid search. */
  fusions: Fusion[];
  /** Metrics a query can choose; empty: the column's index fixes it. */
  metrics: string[];
  threshold: boolean;
  filters: boolean;
  /** Largest k (0: no limit of its own). */
  max_k: number;
  /** The hybrid search names what the keywords search (`keywords_column`). */
  keyword_field?: boolean;
}

export type VectorQuery =
  | { kind: 'dense'; values: number[] }
  | { kind: 'sparse'; indices: number[]; values: number[]; dims?: number | null }
  | { kind: 'text'; text: string };

/** A vector search over one table or collection (`dbine_driver::VectorSearch`). */
export interface VectorSearch {
  column: string;
  query: VectorQuery;
  k: number;
  metric?: string | null;
  threshold?: number | null;
  filters?: { column: string; op: string; values?: unknown[]; sql?: string | null }[];
  keywords?: string | null;
  fusion?: Fusion | null;
  alpha?: number | null;
  /** The vector column's type (element, dims, sparse), when known. */
  column_type?: VectorMeta | null;
  /** The column's vector index as the describe read it. */
  index?: { name?: string | null; metric?: string | null; algorithm?: string | null } | null;
  /** The table's columns, in order, when known. */
  columns?: string[];
  /** Each column's declared type, in `columns`' order. */
  column_types?: string[];
  /** What the keywords search (a text field, a sparse vector). */
  keywords_column?: string | null;
  /** The server's version as the session reported it. */
  server_version?: string | null;
}

/** A search's native query and how to read its result. */
export interface VectorSearchScript {
  text: string;
  /** The result column with each row's score or distance. */
  score_column: string;
  /** Higher is closer (a similarity); false: a distance. */
  higher_is_closer: boolean;
}

/** One index and how it's used (`dbine_driver::IndexUsage`). The last four
 *  fields are derived by the backend (`IndexUsageReport::derive`). */
export interface IndexUsage {
  name: string;
  /** `CLUSTERED`, `NONCLUSTERED`, `CLUSTERED COLUMNSTORE`… */
  kind: string;
  unique: boolean;
  primary_key: boolean;
  /** In key order; descending ones end in ` DESC`. */
  key_columns: string[];
  included_columns: string[];
  filter: string | null;
  size_kb: number | null;
  seeks: number;
  scans: number;
  lookups: number;
  updates: number;
  last_read: string | null;
  last_write: string | null;
  /** The optimizer doesn't use it: disabled, inactive, invisible, ignored or hidden, depending on the engine. */
  disabled?: boolean;
  /** seeks + scans + lookups. */
  reads: number;
  /** This index's reads over the table's (0–1); null when the table has none. */
  read_share: number | null;
  /** Written but never read. */
  unused: boolean;
  /** updates / reads; null without reads. */
  writes_per_read: number | null;
  /** seeks / (seeks + scans), 0–1; null when both are 0. */
  seek_ratio?: number | null;
  /** good ≥ 0.8, warn ≥ 0.5, bad below (columnstore: never bad); null without seeks or scans. */
  seek_health?: 'good' | 'warn' | 'bad' | null;
  /** Set for a vector (similarity search) index: algorithm, metric and build parameters. */
  vector?: import('./schema-types').VectorIndex;
}

/** A table's indexes, their usage and its foreign keys. */
export interface IndexUsageReport {
  /** When the counters started (server time), when the engine says. */
  since: string | null;
  /** false: the login can't see the counters (all 0; see `note`). */
  stats_available: boolean;
  note: string | null;
  indexes: IndexUsage[];
  foreign_keys: import('./schema-types').ForeignKeyDef[];
  /** false: one "used N times" counter (no seeks/scans split): no seek health. */
  seek_scan_split?: boolean;
  /** false: the engine doesn't count index writes (updates/last write unknown, never "unused"). */
  writes_counted?: boolean;
}

/** `Driver::script_mode`: statement by statement, batch by batch (T-SQL `GO`), or one call. */
export type ScriptMode = 'per_statement' | 'batches' | 'whole';

export interface ScriptDefaults {
  /** Go on after a failed statement (the tab's toggle starts here). */
  continue_on_error: boolean;
  /** Ask before an UPDATE / DELETE without WHERE. */
  confirm_unsafe_dml: boolean;
}

export interface ConnectionConfig {
  driver: string;
  host: string;
  port: number;
  database: string;
  username: string | null;
  password: string | null;
  encrypt: boolean;
  trust_server_certificate: boolean;
  read_only: boolean;
  options: Record<string, string>;
}

/** Where a secret field takes its value when it isn't kept in the keychain
 *  (src-tauri: dbine_core::secret_sources::SecretSource; docs/secret-sources.md).
 *  Stored as JSON in the `secret_sources` option, by field key. */
export type SecretSource =
  | { kind: 'command'; command: string; json_key?: string }
  | { kind: 'onepassword'; reference: string; account?: string; json_key?: string; fill_username?: boolean; user_field?: string; secret_account?: string }
  | {
    kind: 'vault'; address?: string; path: string; key: string; namespace?: string; kv_version?: '1' | '2'; ca_file?: string;
    auth?: 'approle'; approle_mount?: string; role_id?: string; secret_account?: string;
  }
  | { kind: 'aws'; secret_id: string; region?: string; profile?: string; json_key?: string; fill_username?: boolean; secret_account?: string }
  | { kind: 'azure'; vault_url?: string; name: string; version?: string; json_key?: string; tenant?: string; secret_account?: string }
  | { kind: 'gcp'; project?: string; secret: string; version?: string; json_key?: string; account?: string; secret_account?: string }
  | {
    kind: 'keepass'; file?: string; entry: string; attribute?: string; key_file?: string;
    master?: 'ask' | 'command' | 'none'; master_command?: string; fill_username?: boolean; user_field?: string; secret_account?: string;
  }
  | {
    kind: 'zoho'; data_center?: string; secret_name: string; attribute?: string; client_id?: string;
    master?: 'ask' | 'command'; master_command?: string; fill_username?: boolean; user_field?: string;
    /** A Zoho account saved on this computer (`SecretAccount`); then no inline sign-in. */
    account?: string;
  }
  | {
    kind: 'vault_db'; address?: string; mount?: string; role: string; static_role?: boolean; namespace?: string; ca_file?: string;
    auth?: 'approle'; approle_mount?: string; role_id?: string; secret_account?: string;
  }
  | {
    kind: 'conjur'; url?: string; conjur_account?: string; login?: string; variable: string; username_variable?: string; json_key?: string; ca_file?: string;
    secret_account?: string;
  }
  | {
    kind: 'ccp'; url?: string; app_id?: string; safe?: string; folder?: string; object?: string; account_user?: string; account_address?: string;
    client_cert?: string; client_key?: string; ca_file?: string; fill_username?: boolean; secret_account?: string;
  }
  | {
    kind: 'delinea'; url?: string; platform_url?: string; username?: string; domain?: string; secret_name: string; attribute?: string;
    master?: 'ask' | 'command'; master_command?: string; fill_username?: boolean; user_field?: string; secret_account?: string;
  }
  | {
    kind: 'bitwarden'; server?: string; item: string; attribute?: string; json_key?: string; client_id?: string;
    master?: 'ask' | 'command'; master_command?: string; fill_username?: boolean; user_field?: string; secret_account?: string;
  }
  | { kind: 'bitwarden_sm'; server?: string; secret: string; json_key?: string; secret_account?: string }
  | {
    kind: 'ssm'; parameter: string; version?: string; region?: string; profile?: string; list_index?: string; json_key?: string;
    fill_username?: boolean; secret_account?: string;
  };
export type SecretSourceKind = SecretSource['kind'];

/** A `secret_source_unlock` error's `unlock`: a master password to ask for
 *  (KeePass, Zoho Vault, Bitwarden set to "ask"). */
export interface SecretSourceUnlock {
  connection_id: string | null;
  connection_name: string;
  field: string;
  /** The field's label (a backend message: `tb()` it). */
  field_label: string;
  kind: 'keepass' | 'zoho' | 'delinea' | 'bitwarden';
  /** The one typed before didn't open it. */
  wrong: boolean;
}

/** One input of an "On connect" template's small form. */
export interface OnConnectInput {
  key: string;
  kind: 'text' | 'name' | 'names' | 'variable' | 'number' | 'bool';
  default: string;
}

/** An "On connect" template ("Agregar…" menu); its label is the UI key
 *  `connection:onConnect.templates.<id>`. */
export interface OnConnectTemplate {
  id: string;
  inputs: OnConnectInput[];
}

/** Where an "On connect" variable's value comes from. `source`: the
 *  connection's `secret_sources` entry for `on_connect.NAME`. */
export type OnConnectVar =
  | { from: 'keychain' }
  | { from: 'ask' }
  | { from: 'env'; name: string }
  | { from: 'source' };

/** An `on_connect_approval` error's `on_connect`: the setup to confirm. */
export interface OnConnectApproval {
  connection_id: string | null;
  connection_name: string;
  text: string;
  vars: Record<string, OnConnectVar>;
}

/** An `on_connect_values` error's `ask`: variables to type for this run. */
export interface OnConnectAsk {
  connection_id: string;
  connection_name: string;
  names: string[];
}

/** `check_on_connect`: the variables a setup uses, and why it can't run. */
export interface OnConnectCheck {
  variables: string[];
  error: string | null;
}

/** A `secret_source_approval` error's `approval`: the definition to confirm. */
export interface SecretSourceApproval {
  connection_id: string | null;
  connection_name: string;
  field: string;
  /** The field's label (a backend message: `tb()` it). */
  field_label: string;
  source: SecretSource;
}

/** "Probar" of a secret field's source: only the value's length. */
export interface SecretSourceTest {
  chars: number;
  /** The secret also had a `username` (AWS, KeePass, Zoho Vault: "fill the user"). */
  username: boolean;
}

/** One thing a source's "Examinar" lists (src-tauri: secret_sources::browse::Entry). */
export interface SecretBrowseEntry {
  /** What goes in the form's input (a group: the `path` to list next). */
  id: string;
  name: string;
  /** Where it is, `/`-separated (absent: at the top). */
  path?: string;
  kind: 'group' | 'item';
  /** Secondary text (an ID, a UUID, a type). */
  detail?: string;
}

/** What `browse_secret_source` returns: names only, never a value. */
export interface SecretBrowseListing {
  entries: SecretBrowseEntry[];
  /** The chosen item's field names (or its JSON keys). */
  fields?: string[];
  /** Everything below the path came at once (the UI walks the groups). */
  complete: boolean;
  truncated: boolean;
  /** The provider searches by text (`query`). */
  search: boolean;
}

/** Fields of the form that map to typed config fields (the rest are options). */
export const TYPED_FIELDS = [
  'host', 'port', 'database', 'username', 'password', 'encrypt', 'trust_server_certificate', 'read_only',
] as const;

export interface SavedConnection {
  id: string;
  name: string;
  color: string | null;
  config: ConnectionConfig;
  save_password: boolean;
  /** Explorer folder; null = top level. */
  folder_id: string | null;
  /** Free labels (prod, dev, qa…) shown in the explorer and used to filter it. */
  tags: string[];
  /** MCP access (docs/mcp.md); null/absent = the global default. */
  mcp_level?: 'disabled' | 'schema' | 'read' | 'write' | null;
  updated_at: string;
  /** A file opened from the OS and not saved yet (src-tauri/src/open_files.rs):
   *  gone at the next start unless "Guardar conexión". */
  temporary?: boolean;
  /** One of the company's, from DBine Enterprise (src-tauri/src/enterprise):
   *  only the company changes it. */
  managed?: boolean;
}

/** A reusable SSH tunnel profile (`dbine_core::ssh_profiles::SshProfile`;
 *  docs/ssh-tunnels.md, "Profiles"): the SSH servers, user, authentication
 *  and accepted keys. Its secrets stay in the keychain, never here. */
export interface SshProfile {
  id: string;
  name: string;
  /** `ssh.alias`, or `ssh.host`, `ssh.port`, `ssh.user`, `ssh.auth`, `ssh.key_path`,
   *  `ssh.jump`; `ssh.trusted` and `secret_sources` (the tunnel's fields only). */
  options: Record<string, string>;
  updated_at: string;
}

/** A profile as Settings lists it (`list_ssh_profiles`): with the connections that use it. */
export interface ListedSshProfile extends SshProfile {
  used_by: { id: string; name: string }[];
}

export interface ConnectionFolder {
  id: string;
  name: string;
  parent_id: string | null;
  color: string | null;
}

export interface SavedQuery {
  id: string;
  connection_id: string;
  database: string;
  name: string;
  sql: string;
  updated_at: string;
  last_run_at: string | null;
}

/** How an engine's key search works (`Driver::key_search`). */
export interface KeySearch {
  /** glob: `*`, `?`, `[…]`, and plain text finds keys containing it; prefix: keys starting with the text. */
  syntax: 'glob' | 'prefix';
  /** The explorer nests keys by it (`user:1:cart` → user › user:1). */
  separator: string;
  /** Types it filters by on the server; empty when it has none. */
  types: string[];
  case_sensitive: boolean;
}

export interface KeyScan {
  pattern: string;
  key_type: string | null;
  cursor: string | null;
  count: number;
}

export interface KeyEntry {
  name: string;
  key_type: string | null;
  /** Milliseconds to expiry; null when it doesn't expire. */
  ttl_ms: number | null;
}

export interface KeyPage {
  keys: KeyEntry[];
  /** Where to go on; null when the search is over. */
  cursor: string | null;
  /** Keys in the database (or range); first page only. */
  total: number | null;
  /** Keys the server looked at for this page. */
  scanned: number;
}

export interface DbObject {
  kind: string;
  schema: string | null;
  name: string;
  parent: string | null;
}

/** Which objects, and which page of them (`ObjectQuery` in Rust): every
 *  filter is optional and they combine. */
export interface ObjectQuery {
  /** Only this schema's objects (null: any schema). */
  schema?: string | null;
  /** Only objects without a schema; `schema` is then ignored. */
  no_schema?: boolean;
  kind?: string | null;
  /** None of these kinds ("Otros": what the driver doesn't declare). */
  not_kinds?: string[];
  /** Names containing this, ignoring case. */
  pattern?: string | null;
  /** This name exactly, ignoring case. */
  name?: string | null;
  /** The previous page's `next`. */
  after?: string | null;
  /** At most this many (0: 1,000). */
  limit?: number;
}

/** A page of objects in the tree's order (`ObjectPage` in Rust); `next`:
 *  more remain, pass it as `after`. */
export interface ObjectPage {
  objects: DbObject[];
  next: string | null;
}

/** A schema of a database, listed even when empty (`SchemaInfo` in Rust). */
export interface SchemaInfo {
  name: string;
  /** Built into the engine (sys, INFORMATION_SCHEMA…): hidden while it has no objects. */
  system: boolean;
}

/** What the explorer loads for a database (`DatabaseObjects` in Rust). */
export interface DatabaseObjects {
  objects: DbObject[];
  /** null: the driver doesn't list schemas (they're derived from the objects). */
  schemas: SchemaInfo[] | null;
}

export interface ObjectRef {
  kind: string;
  schema: string | null;
  name: string;
}

/** "Buscar en la base › Datos" (`search_values`, `dbine_driver::value_search`). */
export type ValueKind = 'text' | 'number' | 'date' | 'uuid' | 'json';
export type ValueMatch = 'exact' | 'contains' | 'starts_with';
export interface KeyPart { column: string; value: Cell }
export interface ValueHit {
  table: ObjectRef;
  /** The column, field or hash field; '' for a key's whole value. */
  column: string;
  kind: ValueKind | string;
  /** As shown: cut to 200 characters around the match. */
  value: string;
  /** `value` is the whole cell. */
  whole: boolean;
  /** The row's primary key. */
  key: KeyPart[];
}
export interface SkippedTable { table: ObjectRef; reason: 'time' | 'error'; message: string }
export interface ValueSearchArgs {
  connection_id: string;
  database: string;
  search_id: string;
  value: string;
  mode: ValueMatch;
  case_sensitive: boolean;
  /** Empty: every schema. */
  schemas: string[];
  /** Text the table's name contains, ignoring case. */
  table_filter: string;
  /** Empty: all five. */
  kinds: ValueKind[];
  max_per_table: number;
  table_time_limit_s: number;
  /** Engines with key search. */
  key_pattern: string;
}
export interface ValueSearchResult {
  hits: ValueHit[];
  /** Tables in scope. */
  tables: number;
  /** Tables searched to the end. */
  searched: number;
  skipped: SkippedTable[];
  /** Tables that reached the per-table maximum. */
  capped: ObjectRef[];
  /** The 10,000-hit cap stopped the search. */
  truncated: boolean;
  cancelled: boolean;
}
/** The `value-search-progress` event: one table done. */
export interface ValueSearchProgress { search_id: string; done: number; total: number; hits: ValueHit[]; skipped: SkippedTable | null; capped: ObjectRef | null }

export interface ColumnInfo {
  name: string;
  data_type: string;
  nullable: boolean;
  primary_key: boolean;
  auto_increment: boolean;
  default_value: string | null;
}

export type Cell = null | boolean | number | string;

/** A row a foreign key can point to (`lookup_rows`): the key's values in key order and its label. */
export interface LookupRow { key: Cell[]; label?: string | null }

/** What a foreign key does to the rows that reference a deleted row (`delete_preview`). */
export type DeleteAction = 'cascade' | 'set_null' | 'set_default' | 'block';

/** One foreign key that points at deleted rows (`delete_preview`). */
export interface ImpactNode {
  /** The table that holds the key. */
  table: ObjectRef;
  constraint: string | null;
  /** The key's columns in `table`, and those they reference one level up. */
  columns: string[];
  ref_columns: string[];
  action: DeleteAction;
  /** The rows it reaches; null when not counted (a limit, or the count failed). */
  rows: number | null;
  error: string | null;
  /** `table` is already above it (a self-reference, a cycle). */
  repeated: boolean;
  /** Its cascade goes on below, but a limit stopped the tree here. */
  truncated: boolean;
  children: ImpactNode[];
}

/** What deleting the grid's marked rows takes with it (`delete_preview`, docs/delete-preview.md). */
export interface DeletePreview {
  /** False: the engine doesn't enforce foreign keys here; no preview. */
  supported: boolean;
  /** False: the connection has them off (SQLite, MySQL): nothing cascades or blocks. */
  enforced: boolean;
  items: ImpactNode[];
  /** Rows that make the delete fail. */
  blocking: number;
  partial: 'depth' | 'nodes' | 'time' | 'failed' | null;
}

/** The type of a vector's numbers (`dbine_driver::VectorElement`). */
export type VectorElement = 'f32' | 'f64' | 'f16' | 'bf16' | 'i8' | 'u8' | 'i32' | 'bit' | 'other';

/** What a column knows about the vectors (embeddings) in it (`dbine_driver::VectorMeta`). */
export interface VectorMeta {
  /** Declared dimensions (absent: any length, or not known). */
  dims?: number;
  element: VectorElement;
  /** Only the non-zero positions are stored; the cells keep the engine's text. */
  sparse?: boolean;
}

export interface ResultColumn {
  name: string;
  type_name: string;
  /** Set when the column holds vectors: its cells are a JSON array of numbers as text, whole. */
  vector?: VectorMeta;
}

/** One key of the data grid's column sort (`dbine_driver::SortKey`); the
 *  first is the primary one. */
export interface SortKey {
  column: string;
  descending: boolean;
}

/** `filtered_browse_query`: an object's browse query with the grid's
 *  filters and sort, and which of them the server applies. */
export interface FilteredBrowse {
  query: string;
  /** The filters are in `query`; false: `reason` says why the engine can't. */
  server_side: boolean;
  reason: string | null;
  /** The sort is in `query` (also when there's none); false: `sort_reason`
   *  says why the engine can't, and the grid sorts the loaded rows. */
  sort_server_side: boolean;
  sort_reason: string | null;
}

export interface StatementResult {
  columns: ResultColumn[];
  rows: Cell[][];
  total_rows: number;
  truncated: boolean;
  rows_affected: number | null;
  /** Statement of the script that produced it (index into `split_script`'s
   *  units); null when the driver got the whole script at once. */
  statement?: number | null;
  /** Where that statement starts in the `sql` sent (JS string index) and its line (1-based). */
  offset?: number | null;
  line?: number | null;
  /** The engine's completion tag ("INSERT 0 3", "Table created"…). */
  tag?: string | null;
  elapsed_ms?: number | null;
  /** Per row, in `rows`' order as it arrived, the exact values of key
   *  columns whose cells can't give them back (MongoDB's compound `_id`):
   *  column → value, or null where the cells do. The grid finds a row by
   *  them; never shown, exported or stored. */
  row_keys?: (Record<string, unknown> | null)[] | null;
  /** False: the editor's read stopped at the display cap, so `total_rows`
   *  is only how far it read ("5.000+"; a click counts it). Absent: exact. */
  total_exact?: boolean;
}

export type MessageLevel = 'info' | 'warning' | 'error';

/** A message of a run, in arrival order (`QueryOutcome.log`). */
export interface Message {
  level: MessageLevel;
  text: string;
  statement: number | null;
  code: string | null;
  /** 1-based line of the `sql` sent. */
  line: number | null;
}

/** A failed statement. `offset` is a JS string index into the `sql` sent. */
export interface ScriptError {
  message: string;
  code: string | null;
  sqlstate: string | null;
  statement: number | null;
  offset: number | null;
  line: number | null;
  /** The script stopped here even if it continues on errors. */
  fatal: boolean;
}

export type TxState = 'idle' | 'open' | 'failed';

export interface QueryOutcome {
  results: StatementResult[];
  messages: string[];
  /** The first failure's text (what older screens show). */
  error: string | null;
  elapsed_ms: number;
  plans: Plan[];
  /** Messages and errors in order; empty from drivers built before it (use `messages`/`error`). */
  log?: Message[];
  errors?: ScriptError[];
  /** The tab's transaction after the run (editor runs, drivers that track it). */
  transaction?: TxState | null;
  /** The session's database after the run, when a statement switched it (`USE`). */
  database?: string | null;
}

/** How `execute_query` runs a script: 'whole' (default, every screen but the
 *  editor), 'auto' (the editor: as the driver says), forced, or 'unit' (a
 *  step-by-step run's statement: one unit of `split_script`, never cut again). */
export type RunMode = 'whole' | 'auto' | 'per_statement' | 'batches' | 'unit';

/** A statement the editor asks about before running: one that changes data
 *  or structure on production, or a `destructive` one (DROP, TRUNCATE,
 *  UPDATE/DELETE without WHERE) on any connection. Offsets are JS string
 *  indices into the `sql` sent. */
export interface ConfirmItem {
  keyword: string;
  start: number;
  end: number;
  line: number;
  destructive: boolean;
}

/** `execute_query`'s answer. With `needs_confirmation`, nothing ran: ask,
 *  then run again with `confirmedUnsafe`. */
export interface ExecuteResponse extends QueryOutcome {
  needs_confirmation?: ConfirmItem[];
  /** A cancel closed the tab's session: its open transaction was rolled back. */
  session_closed?: boolean;
  /** The rows went through the run's `rows` channel in this many messages
   *  (`resultRows.ts`); the results here carry none until they're put back. */
  row_batches?: number;
  /** The run's history entry (a count on click updates its rows). */
  history_id?: number;
}

/** `count_result`: a result's total counted on click. `total` null: cancelled. */
export interface CountResponse {
  total: number | null;
  cancelled?: boolean;
  /** The cancel ended the tab's session (its open transaction is gone). */
  session_closed?: boolean;
}

// -- The results store (src-tauri/src/results_store.rs, docs/results-store.md) --

/** A stored editor run's metadata (`RunMeta`): the store's fields, plus
 *  what the editor kept of it (`composables/resultsStore.ts`). */
export interface StoredRunMeta {
  id: string;
  tab_id: string;
  /** When it last ran (ms). */
  at: number;
  pinned: boolean;
  script?: string;
  connection_id?: string;
  database?: string;
  language?: string;
  plan?: string;
  multi?: { labels: string[]; summary: string } | null;
  line_offset?: number | null;
  run_base?: number;
  /** A named result's name (docs/query-editor.md#named-results). */
  name?: string | null;
  /** A script split into named results: its units' names, its tab's label
   *  and the statement each result left in it came from. */
  parts?: (string | null)[] | null;
  label?: string | null;
  result_sql?: (string | null)[] | null;
}

/** What an editor run asks the store to keep (`execute_query`'s `store`). */
export interface StoreArgs {
  run: StoredRunMeta;
  /** The space every stored result may take. */
  max_bytes: number;
}

/** `results_status`: whether results go to disk, and the space they take. */
export interface ResultsStatus {
  available: boolean;
  /** Why not: no system keychain, DuckDB couldn't open, or the encrypted
   *  file couldn't be set up. */
  reason: 'no_vault' | 'duckdb' | 'setup' | null;
  bytes: number;
}

export type StatementKind = 'sql' | 'block' | 'batch' | 'client_command';

/** A unit of a script (`split_script`); offsets are JS string indices. */
export interface ScriptUnit {
  text: string;
  start: number;
  end: number;
  line: number;
  kind: StatementKind;
  /** `GO 5`: 5. */
  repeat: number;
  /** A client-side error found while splitting (`GO 99999999999`). */
  error?: string;
}

/** Event `query-progress`: a statement of an editor run ended. */
export interface QueryProgress {
  session_id: string;
  statement: number;
  total: number;
  start: number;
  end: number;
  line: number;
  iteration: number;
  repeat: number;
  elapsed_ms: number;
  /** What the statement added, without rows: they arrive through the run's
   *  `rows` channel (`resultRows.ts`). The first is `first_result` among
   *  the run's results. */
  results: StatementResult[];
  first_result: number;
  log: Message[];
  errors: ScriptError[];
}

/** Event `query-message`: a message while a statement runs. */
export interface QueryMessage {
  session_id: string;
  message: Message;
}

/** Where a statement's expected time comes from: its own past runs on this
 *  connection and database, runs of a similar statement (other literals),
 *  or the engine's own statistics. */
export type EtaSource = 'history' | 'similar' | 'engine';

/** One statement's expected time (`query_estimate`, `query-estimate`).
 *  `start`/`end` are UTF-16 offsets in the text sent. */
export interface StatementEta {
  start: number;
  end: number;
  line: number;
  /** Null: nothing to go on. */
  ms: number | null;
  source: EtaSource | null;
  /** The past runs behind it (the engine's executions for `engine`). */
  runs: number;
  /** For `engine`: the engine's statistics it read ("pg_stat_statements", "v$sql"…). */
  engine_source: string | null;
}

/** How long a text is expected to take, statement by statement. */
export interface QueryEstimate {
  statements: StatementEta[];
  /** The sum of the known statements; null: none known. */
  total_ms: number | null;
  /** Statements without an estimate. */
  unknown: number;
}

/** Event `query-estimate`: the estimate of what a run runs, at its start,
 *  and again if the engine's statistics fill some statements. */
export interface QueryEstimateEvent {
  session_id: string;
  estimate: QueryEstimate;
}

/** Progress the engine reports for a running statement. */
export interface StatementProgress {
  /** 0 to 100. */
  percent: number | null;
  remaining_ms: number | null;
  /** What it's doing, in the engine's words. */
  phase: string | null;
  /** Where it comes from ("v$session_longops", "sys.dm_exec_requests"…). */
  source: string;
}

/** Event `query-engine-progress`: every ~2 s once a statement ran longer
 *  than ~3 s, on engines that report it. `progress: null`: nothing to report
 *  (back to the estimate). */
export interface QueryEngineProgress {
  session_id: string;
  statement: number;
  progress: StatementProgress | null;
}

export interface PlanNode {
  op: string;
  detail: string;
  object: string | null;
  total_cost: number | null;
  self_cost: number | null;
  est_rows: number | null;
  actual_rows: number | null;
  executions: number | null;
  /** This operator and everything below it, in total over all executions. */
  actual_ms: number | null;
  /** This operator alone, where the engine reports it per operator. */
  self_ms?: number | null;
  warnings: string[];
  props: [string, string][];
  children: PlanNode[];
}

export interface Plan {
  statement: string;
  root: PlanNode;
  actual: boolean;
  raw_format: string;
  raw: string;
}

export interface ConnectResult {
  server_version: string;
  databases: string[];
  default_database: string;
}

/** Why a connect failed (dbine_driver::ConnectFailureKind). */
export type ConnectFailureKind = 'firewall' | 'timeout' | 'refused' | 'dns' | 'tls' | 'tls_not_offered' | 'tls_untrusted' | 'tls_pin_changed' | 'auth' | 'unknown';

/** "Agregar mi IP al firewall de Azure": the rule that would be created
 *  (src-tauri commands/azure_firewall.rs FirewallPlan). */
export interface AzureFirewallPlan {
  server: string;
  host: string;
  rule_name: string;
  /** ready: az installed and logged in. */
  az: 'ready' | 'missing' | 'logged_out' | 'sandboxed';
}

export interface AzureFirewallRuleAdded {
  server: string;
  resource_group: string;
  subscription: string | null;
  rule_name: string;
  ip: string;
}

/** A "connect" / "auth_failed" error's classification (CommandError's
 *  `detail`, src-tauri/src/error.rs ConnectDetail). */
export interface ConnectDetail {
  kind: ConnectFailureKind;
  /** The server's error number or SQLSTATE ("40615"), or DBine's own
   *  `TLS_LEGACY_ONLY` (a server that only speaks TLS 1.0/1.1). */
  code: string | null;
  /** This client's IP as the server saw it (Azure SQL's 40615 says it). */
  client_ip: string | null;
  /** `tls_pin_changed`: the certificate the server presented (SHA-256 hex),
   *  which "Confiar en el certificado nuevo" pins. */
  presented_pin?: string | null;
}

export interface TestResult {
  ok: boolean;
  message: string;
  /** Why it failed, when the backend could tell (as a failed connect's). */
  detail?: ConnectDetail | null;
}

/** Getters: each read returns the current language (same keys, same order). */
export const FAMILY_LABELS: Record<Family, string> = labelMap({
  relational: 'core:families.relational',
  analytical: 'core:families.analytical',
  document: 'core:families.document',
  key_value: 'core:families.keyValue',
  wide_column: 'core:families.wideColumn',
  search: 'core:families.search',
  vector: 'core:families.vector',
  time_series: 'core:families.timeSeries',
  streaming: 'core:families.streaming',
  graph: 'core:families.graph',
});

// -- profiler (dbine_driver::profiler) --------------------------------------------------------

export interface ProfilerStarted {
  /** complete: every statement; sampled: what's running at each poll. */
  mode: 'complete' | 'sampled';
  source: string;
  /** Server settings switched on to profile; put back at stop. */
  changes: string[];
  note: string | null;
  /** What `reads` / `writes` count on this engine ("páginas", "filas"…). */
  reads_unit?: string | null;
  writes_unit?: string | null;
}

export interface ProfiledStatement {
  /** `YYYY-MM-DD HH:MM:SS.mmm`, UTC. */
  time: string;
  duration_ms: number | null;
  text: string;
  database: string | null;
  user: string | null;
  /** Host or address of the client. */
  client: string | null;
  /** The client's application name (SQL Server's program name…). */
  application: string | null;
  rows: number | null;
  error: string | null;
  detail: string | null;
  /** CPU time, milliseconds (engines that report it). */
  cpu_ms?: number | null;
  /** Reads / writes in the engine's unit (`ProfilerStarted.reads_unit`). */
  reads?: number | null;
  writes?: number | null;
}

// -- server monitor (dbine_driver::monitor) --------------------------------------------------

export type MetricUnit = 'percent' | 'bytes' | 'count' | 'millis' | 'seconds';

export interface Metric {
  key: string;
  label: string;
  group: string;
  unit: MetricUnit;
  value: number | null;
  max: number | null;
  /** Running total since server start: shown as a rate per second. */
  counter: boolean;
  /** What it measures and how to read it (Spanish from the driver: `tb`). */
  help?: string | null;
  /** The view or query the value comes from. */
  source?: string | null;
}

export interface MonitorTable {
  key: string;
  title: string;
  columns: string[];
  rows: unknown[][];
}

export interface MonitorSnapshot {
  metrics: Metric[];
  tables: MonitorTable[];
  info: [string, string][];
  notes: string[];
}

/** What the Backups tab offers for an engine's own backups. */
export interface BackupSpec {
  backup_options: Field[];
  restore: boolean;
  restore_options: Field[];
  delete: boolean;
  history: boolean;
  /** A backup covers the server, not one database: offered on the connection. */
  server_wide: boolean;
  /** Where the scripts run ("" = the tab's database). */
  script_database: string;
  note: string;
}

/** What the "Usuarios y permisos" tab offers for an engine. */
export interface SecuritySpec {
  privileges: string[];
  object_kinds: string[];
  create_user: boolean;
  create_role: boolean;
  passwords: boolean;
  membership: boolean;
  per_database: boolean;
}

/** Which principals can own a schema (`SchemaOwnerKinds` in Rust). */
export type SchemaOwnerKinds = 'both' | 'users' | 'roles';

/** What "Nuevo esquema…" / "Borrar esquema…" offer for an engine (`SchemaSpec` in Rust). */
export interface SchemaSpec {
  /** A schema has an owner, set when creating it. */
  owner: boolean;
  /** Which principals can own a schema (absent: both). */
  owner_kinds?: SchemaOwnerKinds;
  /** Dropping can take its objects with it (CASCADE). */
  cascade: boolean;
  /** Schema-level privileges offered when granting on the new schema. */
  privileges: string[];
  /** Those grants can carry "con opción de otorgar" (absent: true). */
  grant_option?: boolean;
}

/** Whether the login may do one action (`Access` in Rust). */
export type Access = { state: 'unknown' } | { state: 'allowed' } | { state: 'denied'; missing: string };

/** What the login may do on the server (`Permissions` in Rust). */
export interface Permissions {
  backup: Access;
  restore: Access;
  profiler: Access;
  kill_session: Access;
  create_database: Access;
  drop_database: Access;
  manage_security: Access;
  create_schema: Access;
}

/** `check_for_update`'s answer (`UpdateInfo` in Rust). */
export interface UpdateInfo {
  /** The running app's version. */
  current: string;
  /** The latest release's version, without the leading `v`. */
  latest: string;
  /** `latest` is newer than `current`. */
  available: boolean;
  /** The release page (opened with `openReleasePage`). */
  url: string;
  /** The release notes as written (Markdown), already cut short. */
  notes: string;
  published_at: string | null;
  /** This install can download and install `latest` by itself. */
  installable: boolean;
  /** `installable` and automatic updates on (`DBINE_AUTO_UPDATE` not turning
   *  them off): download in the background, no notice. */
  auto: boolean;
  /** Why it can't: a build without the updater key, macOS not run from an
   *  installed app, a deb/rpm/MSI install, no updater manifest, or the
   *  Flathub build (Flatpak updates it: nothing was checked). */
  reason: 'unsigned' | 'location' | 'package' | 'portable_location' | 'no_manifest' | 'flatpak' | null;
  /** The update's state in this run (`ready`: downloaded, waiting for the restart). */
  phase: 'idle' | 'downloading' | 'ready';
  /** The window driving the update (its label). */
  owner: string | null;
}

/** What the first launch after an update shows (`whats_new`). */
export interface WhatsNew {
  previous: string;
  current: string;
  /** The changelog sections after `previous`, newest first (Markdown). */
  notes: string;
}

/** `update-progress` (to the update's window only). */
export interface UpdateProgress {
  phase: 'downloading' | 'verifying';
  downloaded: number;
  total: number | null;
}

/** What to look for (`dbine_driver::DependencyTarget`): an object, or one of its columns. */
export interface DependencyTarget {
  object: ObjectRef;
  column?: string | null;
}

export type Relation = 'foreign_key' | 'index' | 'check' | 'code';
export type Confidence = 'confirmed' | 'probable' | 'review';

export interface Mention {
  line: number;
  text: string;
  /** Inside a string: dynamic SQL. */
  dynamic: boolean;
}

/** Something that depends on the target (`dbine_driver::Dependent`). */
export interface Dependent {
  kind: string;
  schema: string | null;
  name: string;
  parent: string | null;
  relation: Relation;
  confidence: Confidence;
  detail: string | null;
  mentions: Mention[];
}

export interface DependencyReport {
  items: Dependent[];
  /** Definitions read. */
  scanned: number;
  /** Objects whose definition couldn't be read. */
  unreadable: string[];
  note: string | null;
  /** `getReferences`: what the target reads from outside the database. */
  external?: ExternalRef[];
  /** `getDependents`: the server's jobs whose steps run or name the target. */
  jobs?: JobDependent[];
  /** What to tell about the jobs read, each a whole message (translate with `tb`). */
  job_notes?: string[];
  /** `getDependents`: what outside the database reads the target (a Power BI report or dashboard reading a model). */
  external_users?: ExternalRef[];
}

/** What part of a database to draw (`dbine_driver::dependencies::LineageScope`). */
export interface LineageScope {
  /** Empty: all the schemas. */
  schemas?: string[];
  /** Empty: every kind that can be part of a lineage. */
  kinds?: string[];
  /** Objects kept at most; 0 or none: the backend's default. */
  limit?: number;
  /** Add the server's jobs, with what their steps use. */
  jobs?: boolean;
}

/** One chunk of a lineage read in pieces (`dbine_driver::dependencies::LineageStep`). */
export interface LineageStep {
  stage: string;
  offset: number;
  len: number;
  total: number;
  skip?: boolean;
}

/** An edge of the database lineage: `from` is used by `to`. */
export interface LineageEdge {
  from: ObjectRef;
  to: ObjectRef;
  relation: Dependent['relation'];
  confidence: Confidence;
  detail?: string | null;
  mentions?: Mention[];
}

/** A server job and what its steps use. */
export interface LineageJob {
  id: string;
  name: string;
  kind: string;
  group?: string | null;
  uses: Dependent[];
  external: ExternalRef[];
}

/** What the lineage cache holds for a database and scope (`lineage_graph_cached`): both `null` when
 *  nothing was stored yet. `updated_at` is RFC 3339. */
export interface CachedLineage {
  graph: LineageGraph | null;
  updated_at: string | null;
}

/** The lineage of a whole database (`dbine_driver::dependencies::LineageGraph`). */
export interface LineageGraph {
  objects: ObjectRef[];
  edges: LineageEdge[];
  external?: { source: ExternalRef; to: ObjectRef }[];
  /** What outside the database reads its objects (Power BI reports and dashboards reading a model). */
  consumers?: { consumer: ExternalRef; from: ObjectRef }[];
  jobs?: LineageJob[];
  scanned: number;
  unreadable: string[];
  truncated: boolean;
  /** What to tell the user, each a whole message (translate with `tb`). */
  notes: string[];
  job_notes?: string[];
  /** The chunk to read to finish the graph; none: it is complete. */
  next?: LineageStep | null;
  /** Chunks that couldn't be read: the graph lacks what they hold. */
  failed?: LineageStep[];
}

/** A server job whose steps run or name the target
 *  (`dbine_driver::JobDependent`): its `id` is the jobs calls' one. */
export interface JobDependent {
  id: string;
  name: string;
  /** The engine's word for it ("SQL Server Agent", "pg_cron"…). */
  kind: string;
  group?: string | null;
  /** The steps that run or name the target, by name. */
  steps?: string[];
  confidence: Confidence;
  mentions?: Mention[];
}

/** A source outside the database (`dbine_driver::ExternalRef`): a Power BI
 *  partition's, a linked server, a foreign table's remote one. */
export interface ExternalRef {
  system?: string | null;
  server?: string | null;
  database?: string | null;
  schema?: string | null;
  name?: string | null;
  detail?: string | null;
  mentions?: Mention[];
}

/** A saved connection a lineage source may be (`lineage_resolve_source`): `link` the one the user
 *  chose before, `auto` the one whose host and database match, `enterprise` a managed one the
 *  server allows this person. */
export interface SourceCandidate {
  connection_id: string;
  name: string;
  driver: string;
  /** `internal`: the connection the lineage made for this source (hidden from the explorer). */
  via: 'link' | 'auto' | 'enterprise' | 'internal';
}

/** Which connection a source outside the database belongs to. `prefill` (no credentials) only when `status` is `none`. */
/** The connection that opens a source (`lineage_open_source`): a saved one, or a temporary one made
 *  from the source (not saved, read-only). `needs_user`: ask for the login and call again with it. */
export interface OpenedSource {
  connection_id: string;
  name: string;
  driver: string;
  needs_user: boolean;
  /** Its password is kept in the keychain ("Recordar en este equipo"). */
  remembered: boolean;
}

export interface SourceMatch {
  status: 'one' | 'many' | 'none';
  /** The source's stable signature: what `lineage_link_source` remembers the choice by. */
  signature: string;
  candidates: SourceCandidate[];
  prefill: ConnectionConfig | null;
  /** Its engine asks for a user and a password: the panel shows the login form. */
  needs_login: boolean;
}

/** Where a source's object is in the connection that holds it (`lineage_locate_source`). */
export interface LocatedSource {
  database: string;
  object: ObjectRef;
}

/** Something in another connection that reads an object (`get_cross_users`): a Power BI table. */
export interface CrossUser {
  connection_id: string;
  connection_name: string;
  database: string;
  object: ObjectRef;
  detail: string | null;
}

/** Who reads an object from other connections, and what was searched to know it. */
export interface CrossUsers {
  users: CrossUser[];
  searched: { connection_id: string; name: string; models: number; cached: boolean }[];
  /** Each a whole message (translate with `tb`). */
  notes: string[];
}

/** What "Renombrar…" renames (`dbine_driver::RenameTarget`). */
export type RenameTarget =
  | { what: 'object'; object: ObjectRef; parent?: string | null }
  | { what: 'column'; table: ObjectRef; column: string }
  | { what: 'index'; table: ObjectRef; index: string }
  | { what: 'constraint'; table: ObjectRef; constraint: string }
  | { what: 'schema'; database?: string | null; schema: string }
  | { what: 'database'; database: string };

/** What a driver renames and how (`dbine_driver::RenameSpec`). */
export interface RenameSpec {
  kinds: string[];
  columns: boolean;
  indexes: boolean;
  constraints: boolean;
  schemas: boolean;
  /** Dependent kinds the engine updates by itself. */
  tracked: string[];
  replace: 'drop_create' | 'create_or_replace' | 'create_or_alter';
  references: 'sql' | 'pipeline' | 'none';
  fold: 'lower' | 'upper' | 'none';
  transactional: boolean;
  note: string | null;
  /** `replace` for some kinds of dependent only. */
  replace_kinds: Record<string, 'drop_create' | 'create_or_replace' | 'create_or_alter'>;
  /** Kinds that may keep rows of their own (start unselected unless `TO`). */
  holds_rows: string[];
  /** Run after the whole script (`{schema}` = the target's schema). */
  epilogue: string | null;
  /** `tracked` for some targets only (the object's kind, `column`, `index`…). */
  tracked_for?: Record<string, string[]>;
  /** Dependents dropped and created again lose their grants (false: none to lose). */
  grants_on_objects?: boolean;
  /** The app reads an object rename's table (`RenameRequest::table`). */
  wants_table?: boolean;
  /** It renames databases (`RenameTarget::Database`). */
  databases?: boolean;
  /** The database a database rename runs in (null: none). */
  database_from?: string | null;
  /** What the dialog says first about a database rename. */
  database_note?: string | null;
  /** A database rename moves its contents one by one. */
  database_moves?: boolean;
}

/** One object of a database being renamed (`rename::DatabaseObject`). */
export interface DatabaseObject { kind: string; schema: string | null; name: string; definition: string | null }

/** A rename to script (`dbine_driver::RenameRequest`). */
export interface RenameRequest {
  target: RenameTarget;
  new_name: string;
  table?: import('./schema-types').TableSchema | null;
  definition?: string | null;
}

export interface RenameEdit { line: number; before: string; after: string }
export type UnresolvedReason = 'in_string' | 'qualified' | 'other_schema' | 'case' | 'maybe_function' | 'ambiguous_column' | 'alias_named_like_schema';
export interface RenameUnresolved { line: number; text: string; reason: UnresolvedReason }
export type ManualReason = 'dynamic' | 'unreadable' | 'not_rewritten' | 'no_match' | 'shared_routine';

/** What happens to a dependent (`commands::rename::Action`). */
export type RenameAction =
  | { kind: 'engine' }
  | { kind: 'tracked' }
  | { kind: 'manual'; reason: ManualReason; unresolved?: RenameUnresolved[] }
  | {
    kind: 'rewrite'; object: import('./compare').CodeObject; edits: RenameEdit[]; unresolved: RenameUnresolved[];
    schemabound: boolean; default_selected: boolean;
    /** What reads it, dropped with it and created again unchanged. */
    carried: import('./compare').CodeObject[];
  };

export interface RenameImpactItem { dependent: Dependent; action: RenameAction; original: string | null }

/** `rename_impact` (`commands::rename::RenameImpact`). */
export interface RenameImpact {
  items: RenameImpactItem[];
  scanned: number;
  unreadable: string[];
  note: string | null;
  spec_note: string | null;
  /** Another object already has the new name. */
  collides: boolean;
  /** The new name as the script writes it (quoted when needed). */
  quoted_name: string;
  /** The script runs in one transaction. */
  atomic: boolean;
  definition: string | null;
  table: import('./schema-types').TableSchema | null;
  /** A database rename: the other sessions on it, which the rename ends. */
  sessions?: import('./locks').ServerProcess[];
  /** A database rename that moves its contents: back to `rename_script`. */
  objects?: DatabaseObject[];
  /** A database rename: the database the script runs in ('' : none). */
  run_on?: string | null;
}

/** The calling window (`windows::WindowRole`). */
export interface WindowRole {
  label: string;
  /** Restores and saves the tabs and the AI conversation. */
  primary: boolean;
  window_count: number;
}

/** A running background task, as a window reports it (`windows::TaskSummary`). */
export interface TaskSummary {
  id: string;
  title: string;
}

/** A running task and the window it belongs to (`windows::RunningTask`). */
export interface RunningTask {
  label: string;
  id: string;
  title: string;
}

export type StateChangeKind =
  | 'connection' | 'ssh_profile' | 'folder' | 'explorer' | 'query' | 'migration' | 'context' | 'diagram'
  | 'setting' | 'library' | 'history' | 'backup' | 'restore' | 'project';

/** What a write to the local state changed (`dbine_core::StateChange`),
 *  the payload of the "state-changed" event every window gets. */
export interface StateChange {
  kind: StateChangeKind;
  id: string | null;
  connection_id: string | null;
  database: string | null;
}

// -- "Ejecutar en varias bases…" (src-tauri/src/commands/multi_db.rs) --------

/** How a database of a multi-database run ended ('skipped': never started, the run was cancelled first). */
export type MultiDbStatus = 'ok' | 'error' | 'cancelled' | 'skipped';

/** One database's outcome (`DbRun`). */
export interface MultiDbRun {
  database: string;
  status: MultiDbStatus;
  error: string | null;
  /** Rows of its result sets (before the max-rows cut). */
  rows: number;
  rows_affected: number | null;
  elapsed_ms: number;
  /** Its result sets, minus the one merged into the shared grid. */
  results: StatementResult[];
  messages: string[];
}

/** What `run_multi_db` returns (`MultiDbResponse`). */
export interface MultiDbResponse {
  /** Nothing ran: the script isn't read-only (first writing keyword; '' when
   *  the engine's language can't be checked). Run again with `confirmedWrite`. */
  needs_confirmation: string | null;
  /** Every database's first result set in one grid, with `base` first. */
  merged: StatementResult | null;
  databases: MultiDbRun[];
  cancelled: boolean;
  elapsed_ms: number;
}

/** `multi-db-progress`: a database ended. */
export interface MultiDbProgress {
  run_id: string;
  database: string;
  status: MultiDbStatus;
  rows: number;
  elapsed_ms: number;
  error: string | null;
  done: number;
  total: number;
}

// -- Proyectos: git repos of scripts linked to this machine --------------------
// (src-tauri/src/commands/projects.rs, projects_git.rs; docs/projects.md)

export interface ProjectTarget { connection_id: string; database: string }
export interface ProjectBinding {
  /** Used when the repo has no environments, or none is active. */
  direct: ProjectTarget | null;
  /** Alias (from .dbine.json) → the user's connection + database. Local only. */
  environments: Record<string, ProjectTarget>;
  /** Alias in use; null = `direct`. */
  active_environment: string | null;
}
export interface Project { id: string; name: string; path: string; binding: ProjectBinding; sort_order: number; created_at: string; updated_at: string }
export interface ProjectEnvironment { name: string; engine: string | null; confirm_run: boolean; description: string }
export interface ProjectManifest { version: number; name: string | null; engine: string | null; environments: ProjectEnvironment[]; default_environment: string | null }
export interface ProjectInfo extends Project { exists: boolean; is_repo: boolean; manifest: ProjectManifest | null; manifest_error: string | null; manifest_warnings: string[] }
/** U = untracked, C = conflict. */
export type ChangeMark = 'M' | 'A' | 'U' | 'D' | 'R' | 'C';
export interface FileChange { path: string; orig_path: string | null; index: string; worktree: string; mark: ChangeMark }
export interface ProjectStatus {
  git: boolean; exists: boolean; is_repo: boolean; branch: string | null; detached: boolean; head: string | null;
  upstream: string | null; remote: string | null; has_remote: boolean; ahead: number; behind: number; changes: FileChange[]; truncated: boolean;
  operation: 'merge' | 'rebase' | 'cherry-pick' | 'revert' | null; last_commit: string | null; fetch_error: string | null; identity_missing: boolean;
}
export interface FsEntry { name: string; path: string; is_dir: boolean; symlink: boolean; size: number; ignored: boolean }
export interface FileContent { path: string; text: string; eol: 'lf' | 'crlf'; bom: boolean; mtime_ms: number; size: number; hash: string }
export interface FileStat { path: string; exists: boolean; mtime_ms: number; size: number; hash: string }
export interface WriteOut { written: boolean; conflict: boolean; stat: FileStat }
export interface FileDiff { path: string; orig_path: string | null; mark: ChangeMark; before: string | null; after: string | null; binary: boolean; too_large: boolean }
export interface ProjectPullOut { up_to_date: boolean; updated: string[]; conflicts: string[]; operation: string | null; note?: string | null }
export interface ProjectSyncOut extends ProjectPullOut { pushed: boolean }
export interface FolderInspect { path: string; exists: boolean; is_repo: boolean; repo_root: string | null; already_linked: string | null; suggested_name: string; has_manifest: boolean; empty: boolean }
export interface GitProgress { op_id: string; phase: string; percent: number | null }
export interface ProjectFilesChanged { project_id: string; paths: string[]; reason: 'write' | 'create' | 'rename' | 'delete' | 'pull' | 'discard' | 'operation' | 'checkout' }

// Feedback (src-tauri/src/commands/feedback.rs): what the optional
// diagnostics of "Enviar comentarios" can say about the machine.
export interface FeedbackSystemInfo { app_version: string; os: string; arch: string }

// Notebooks (src-tauri/src/notebook.rs, docs/notebooks.md): SQL and text
// cells saved as Jupyter .ipynb, with result previews. Targets are names
// only (never ids or credentials).
export interface NotebookTarget {
  /** A connection's NAME. */
  connection: string | null;
  database: string | null;
  /** A project environment's name (.dbine.json). */
  environment: string | null;
  /** "DataFrame SQL": DuckDB SQL over the cells above (no connection). */
  results?: boolean;
}
/** `foreign`: a Python / R… cell from elsewhere, read-only, kept unchanged.
 *  `write`: writes a DataFrame into a table (src-tauri notebook::write). */
export type CellKind = 'markdown' | 'sql' | 'foreign' | 'write';
/** `dbine_driver::WriteMode`. */
export type WriteMode = 'insert' | 'update' | 'upsert' | 'replace';
/** A DataFrame column written into a target column. */
export interface ColumnPair { source: string; target: string }
/** A write cell's definition, as the file keeps it (`notebook::WriteCell`):
 *  the target by name, never ids or credentials; never rows. */
export interface WriteCell {
  /** The cell whose DataFrame is written (its name). */
  source: string | null;
  target: NotebookTarget | null;
  schema: string | null;
  table: string | null;
  /** "Crear tabla nueva". */
  create: boolean;
  mode: WriteMode;
  /** Target columns. */
  keys: string[];
  /** null: by name. */
  mapping: ColumnPair[] | null;
}
/** A write cell's last run (`notebook::WriteSummary`; the file keeps all but `warnings`). */
export interface WriteSummary {
  inserted: number;
  updated: number;
  deleted: number;
  ran_at: string;
  duration_ms: number;
  target_label: string | null;
  error: string | null;
  warnings?: string[];
}
export interface StoredColumn {
  name: string;
  type_name: string;
  /** Set when the column holds vectors (the result's mark); the file keeps it. */
  vector?: VectorMeta;
}
export interface StoredStatement {
  columns: StoredColumn[];
  rows: Cell[][];
  /** Rows the query returned (before any cap). */
  rows_total: number;
  /** Rows kept in the file. */
  rows_kept: number;
  /** The preview was cut (row cap, byte cap, or the run itself was capped). */
  truncated: boolean;
  rows_affected: number | null;
  statement: string | null;
}
export interface CellResult {
  results: StoredStatement[];
  messages: string[];
  error: string | null;
  /** RFC 3339 UTC. */
  ran_at: string;
  duration_ms: number;
  /** Driver id. */
  engine: string | null;
  /** "Ventas prod › ventas". */
  target_label: string | null;
  /** The stored messages or error were cut to fit the cell's byte cap. */
  truncated?: boolean;
  /** The notebook parameters' values that produced it (those its cell uses). */
  params?: Record<string, string | number | boolean | null> | null;
}
export interface NotebookCell {
  /** Stable id (nbformat 4.5 cell id). */
  id: string;
  kind: CellKind;
  source: string;
  /** Foreign: its language; SQL: "sql" or the engine's language. */
  language: string | null;
  /** Overrides the notebook's target. */
  target: NotebookTarget | null;
  /** SQL cells: its name as a table for "DataFrame SQL" cells. */
  name?: string | null;
  /** false = "No guardar el resultado" (the summary stays, the rows don't). */
  keep_result: boolean;
  /** Chart settings and aggregated points, opaque to the backend. */
  chart: unknown | null;
  execution_count: number | null;
  result: CellResult | null;
  /** Foreign cells only: the original nbformat cell, written back unchanged. */
  raw: unknown | null;
  /** Write cells: what they write and where. */
  write?: WriteCell | null;
  /** Write cells: their last run. */
  write_result?: WriteSummary | null;
}
export interface Notebook {
  target: NotebookTarget | null;
  /** false = "Guardar sin resultados". */
  save_results: boolean;
  /** The file said `save_results` itself (not written; a foreign notebook
   *  in a git project then gets the project's default, without results). */
  save_results_set?: boolean;
  cells: NotebookCell[];
  /** Values asked for when it runs, used by the cells as `{{name}}`
   *  (src-tauri/src/notebook/params.rs). Older files: absent. */
  parameters?: NotebookParameter[];
  /** How it was read: "dbine" | "ads" | "jupyter". */
  origin: string;
  /** Notebook-level metadata DBine doesn't own, kept on save. */
  extra_metadata: unknown;
  /** Things ignored on read (Spanish, translated with tb()). */
  warnings: string[];
}
export interface NotebookRead { notebook: Notebook; text_hash: string }
/** A notebook parameter's type: texto, número, fecha, fecha y hora, booleano, lista fija. */
export type NotebookParamType = 'text' | 'number' | 'date' | 'datetime' | 'boolean' | 'list';
export type NotebookParamValue = string | number | boolean | null;
export interface NotebookParameter {
  name: string;
  type: NotebookParamType;
  default?: NotebookParamValue;
  description?: string | null;
  required?: boolean;
  /** `list`: the values offered (text). */
  options?: string[];
}
/** What a cell's run sends with its text (`{{name}}` in it). */
export interface RunParams {
  definitions: NotebookParameter[];
  values: Record<string, NotebookParamValue>;
}

// "DataFrame SQL" (src-tauri/src/notebook/local.rs): a cell's DuckDB
// SQL over the results of the cells above.
/** A SQL cell above, as `notebook_run_local` gets it. */
export interface LocalSource {
  name: string;
  /** It runs on the notebook's results too. */
  local: boolean;
  sql: string;
  connection_id: string | null;
  database: string | null;
  /** Its last run here (the run counter). */
  run: number | null;
  /** That run's rows, when complete and of exactly `sql` (its first result set). */
  rows: { columns: ResultColumn[]; rows: Cell[][] } | null;
}
/** How a table got into the notebook's DuckDB database. */
export interface LoadedTable {
  name: string;
  rows: number;
  capped: boolean;
  /** Already there from an earlier run. */
  cached: boolean;
  /** `run`: its run here; `query`: its query ran again; `local`: from the tables above;
   *  `file`: read from local files (`name` is the file, or the paths as written). */
  origin: 'run' | 'query' | 'local' | 'file';
  /** Some columns had values not of their type: loaded as text. */
  as_text: boolean;
  elapsed_ms: number;
  /** The files read (`origin: 'file'`). */
  files?: DataFile[];
}
/** A local file a results cell read (`read_csv('…')`, `st_read('…')`, `sqlite_scan('…', '…')`…), as it was then. */
export interface DataFile {
  /** Canonical path. */
  path: string;
  /** Shortened: relative to the notebook's folder, or with `~`. */
  display: string;
  size: number;
  mtime_ms: number;
  /** The glob it was found by, resolved to its folder (`/Users/ana/exports/ventas_*.csv`). */
  pattern?: string;
  /** Its content changed since this notebook last read it: its modification time then. */
  previous_mtime_ms?: number;
  /** Files read with it (a shapefile's .shx, .dbf, .prj…; a SQLite file's
   *  pending -wal): approved and granted with it. */
  sidecars?: DataFile[];
  /** An object on the web or in cloud storage (`notebook::remote`): the host,
   *  or the bucket with its cloud ("ventas (Amazon S3)"), shown first. Its
   *  `path` is the canonical URL (before approval, maybe a pattern); before
   *  approval nothing was fetched, so `size` and `mtime_ms` are 0. */
  host?: string;
  /** Its ETag (or Last-Modified and size), for the change notice. */
  version?: string;
}
/** "Este notebook quiere leer estos archivos" (`notebook::access::ApprovalRequest`). */
export interface FileApprovalRequest {
  /** For notebookApi.decideFiles and the run that follows. */
  token: string;
  files: DataFile[];
  /** The notebook is saved: "Permitir siempre" can be remembered. */
  saved: boolean;
}
export type FileDecision = 'once' | 'always' | 'deny';
/** A file or pattern a notebook may read (`dbine_core::file_grants::FileGrant`). */
export interface FileGrant {
  /** The notebook file (canonical path). */
  notebook: string;
  target: string;
  pattern: boolean;
  /** RFC 3339. */
  granted_at: string;
}
/** `approval`: nothing ran; the cell reads files nobody allowed yet. */
export interface RunLocalResponse { outcome: QueryOutcome; loaded: LoadedTable[]; approval?: FileApprovalRequest }

// Write cells (src-tauri/src/notebook/write.rs): a DataFrame into a table.
/** Where it goes (camelCase: it's a command argument). */
export interface WriteTarget { connectionId: string; database: string; schema: string | null; table: string; create: boolean }
/** What the form needs of a target (`notebook::write::TargetInfo`). */
export interface WriteTargetInfo {
  modes: WriteMode[];
  /** One transaction: a failure leaves the table as it was. */
  atomic: boolean;
  /** Documents or keys: any field name goes. */
  schemaless: boolean;
  /** null: no table given, or it doesn't exist. */
  columns: ColumnInfo[] | null;
}
export interface PlannedColumn { source: string; source_type: string; target: string; target_type: string; converted: boolean }
/** What `notebook_write_prepare` found; its token is for the confirmed run, once. */
export interface WritePlan {
  token: string;
  rows: number;
  /** "Ventas prod › ventas › dbo.resumen". */
  target_label: string;
  connection: string;
  database: string;
  table: string;
  engine: string;
  columns: PlannedColumn[];
  unmatched_source: string[];
  unmatched_target: string[];
  keys: string[];
  preview: { columns: string[]; rows: Cell[][] };
  warnings: string[];
  /** The CREATE TABLE that runs first. */
  create?: string;
  atomic: boolean;
}
export interface WritePrepareResponse { plan?: WritePlan; loaded: LoadedTable[]; approval?: FileApprovalRequest }
export interface WriteOutcome {
  inserted: number;
  updated: number;
  deleted: number;
  atomic: boolean;
  elapsed_ms: number;
  target_label: string;
  warnings: string[];
  created: boolean;
}

// -- Charts over the whole result (`dbine_driver::aggregate`, chart_aggregate) --

/** A measure's aggregate (the chart's "Agregación" ids). */
export type AggFn = 'count' | 'sum' | 'avg' | 'min' | 'max';
/** `func` over `column`; `column: null` is COUNT(*) (only with 'count').
 *  COUNT(column) counts its non-null cells. */
export interface Measure {
  column: string | null;
  func: AggFn;
}
/** A grouped chart: one category per `x` value, one series per measure
 *  (per measure and `split` value with a split). `x` null: the measures over
 *  the whole result (a KPI), one category (null) and no split. Columns as
 *  the query's result names them. */
export interface AggregateSpec {
  x: string | null;
  split: string | null;
  measures: Measure[];
  /** Most groups (x, or x × split pairs) in the answer (1–100000; default 1000). */
  max_groups?: number;
  /** Grouping columns after `x` and `split` (needs both): a pivot's further fields. */
  more?: string[];
}
/** What `chart_aggregate` computes. Histograms and box plots always run in DBine. */
export type ChartKind =
  | ({ kind: 'group' } & AggregateSpec)
  /** Equal-width bins (1–200, default 20) between the column's min and max. */
  | { kind: 'histogram'; column: string; bins?: number }
  /** Min, quartiles (linear interpolation), max and Tukey's whiskers per
   *  `by` value (one box with `by` null); at most `max_groups` boxes
   *  (default 50). */
  | { kind: 'box'; column: string; by: string | null; max_groups?: number };
/** One series: measure `measure` (index in `measures`) for split value
 *  `split` (null without a split, or the NULL split value); one value per
 *  category, null where the group has none. */
export interface ChartSeries {
  measure: number;
  split: string | null;
  values: (number | null)[];
}
/** `counts[i]` values in [edges[i], edges[i + 1]) (the last bin closed). */
export interface ChartHistogram {
  edges: number[];
  counts: number[];
  nulls: number;
  non_numeric: number;
}
export interface BoxStats {
  /** The `by` value; null: NULL, or no `by`. */
  category: string | null;
  count: number;
  min: number;
  q1: number;
  median: number;
  q3: number;
  max: number;
  /** Tukey's whiskers: the lowest and highest values within 1.5 IQR of the box. */
  whisker_low: number;
  whisker_high: number;
  /** Values past the whiskers. */
  outlier_count: number;
  /** The most extreme of them (at most 100), ascending. */
  outliers: number[];
}
/** A chart's data over the whole result of its query. Category and split
 *  labels are the cells as `String(v)` gives them; null is NULL (show the
 *  chart's own "(nulo)" label). */
export interface ChartAggregate {
  categories: (string | null)[];
  series: ChartSeries[];
  boxes: BoxStats[] | null;
  histogram: ChartHistogram | null;
  /** 'server': the engine grouped the rows; 'client': DBine read them. */
  method: 'server' | 'client';
  rows_scanned: number | null;
  /** The client path stopped at 1,000,000 rows: the chart covers those. */
  rows_capped: boolean;
  /** More groups than `max_groups`: the last ones were left out. */
  groups_truncated: boolean;
}
/** One group of a pivot (`dbine_driver::GroupStats`): its key values (row
 *  fields, then column fields; the cells as `String(v)` gives them, null:
 *  NULL), its rows, and its measures in the order asked (null: none). */
export interface GroupStats {
  keys: (string | null)[];
  n: number;
  values: (number | null)[];
  /** The client path's: per measure, how many of its cells were numbers
   *  (an average's divisor). Absent from the server, whose COUNT of a
   *  summed column counts numbers. */
  numbers?: number[];
}
/** What `pivot_aggregate` returns: the groups over the whole result. */
export interface PivotGroups {
  groups: GroupStats[];
  /** 'server': the engine grouped the rows; 'client': DBine read them. */
  method: 'server' | 'client';
  rows_scanned: number | null;
  /** The client path stopped at 1,000,000 rows: the groups cover those. */
  rows_capped: boolean;
  /** More than 100,000 groups: the last ones (in key order) were left out. */
  groups_truncated: boolean;
  /** The client path kept at most 200,000 groups and left out the rows of
   *  later ones, anywhere: show no totals. */
  groups_dropped: boolean;
}


/** The kinds of secret-manager account (dbine_core::secret_accounts::AccountConfig). */
export type SecretAccountKind = 'zoho' | 'bitwarden' | 'bitwarden_sm' | 'vault' | 'delinea' | 'conjur' | 'ccp' | 'onepassword' | 'aws' | 'azure' | 'gcp' | 'keepass';

/** What an account signs in with, by kind (dbine_core::secret_accounts::AccountConfig;
 *  the defaults are left out). Secrets aren't here. */
export type SecretAccountConfig =
  | { kind: 'zoho'; data_center: string; client_id: string; master?: 'ask' | 'command'; master_command?: string }
  | { kind: 'bitwarden'; server: string; client_id: string; master?: 'ask' | 'command'; master_command?: string }
  | { kind: 'bitwarden_sm'; server: string }
  | { kind: 'vault'; address: string; namespace?: string; ca_file?: string; auth?: 'approle'; approle_mount?: string; role_id?: string }
  | { kind: 'delinea'; url: string; platform_url?: string; username: string; domain?: string; master?: 'ask' | 'command'; master_command?: string }
  | { kind: 'conjur'; url: string; conjur_account: string; login: string; ca_file?: string }
  | { kind: 'ccp'; url: string; app_id: string; client_cert?: string; client_key?: string; ca_file?: string }
  | { kind: 'onepassword'; account: string }
  | { kind: 'aws'; profile?: string; region: string }
  | { kind: 'azure'; tenant?: string; vault_url: string }
  | { kind: 'gcp'; project: string; account?: string }
  | { kind: 'keepass'; file: string; key_file?: string; master?: 'ask' | 'command' | 'none'; master_command?: string };

/** A secret manager's account saved on this computer (dbine_core::secret_accounts):
 *  never exported nor synced; its secrets are in the keychain. The config's
 *  fields are flattened next to these. */
export type SecretAccount = SecretAccountConfig & {
  id: string;
  label: string;
  /** Who signed in, as the manager said ('' when it didn't). */
  identity: string;
  created_at: string;
  updated_at: string;
};

/** `connect_secret_account`'s answer: the account saved and what the check
 *  found besides who signed in (a backend message: `tb()` it; '' if none). */
export interface ConnectedAccount {
  account: SecretAccount;
  detail: string;
}

/** "Conectar Zoho Vault", step 3: the code exchanged (src-tauri: accounts::ZohoExchanged). */
export interface ZohoExchanged {
  pending: string;
  data_center: string;
  identity: string;
}
