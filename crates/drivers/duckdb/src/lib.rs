//! DuckDB, embedded through the `duckdb` crate. Its native library is
//! downloaded on first use and loaded at runtime (`loader`). The
//! connection is synchronous, so every call runs on a blocking thread and
//! `interrupter` stops the statement in flight.
//!
//! A DuckDB file can be opened only once per process, so sessions on the same
//! file share one database instance (each gets its own connection to it).

mod backup;
mod files;
mod functions;
mod index_usage;
mod loader;
mod monitor;
mod objects_page;
mod permissions;
mod plan;
mod properties;
mod rename;
mod schema;
mod settings;
mod stats;
mod transfer;
mod vector;
mod vector_search;

use async_trait::async_trait;
use dbine_driver::sql::{
    leading_keyword, quote_ident, select_top, split_script, strip_comments, Limit, Quote,
    ScriptDefaults, ScriptDialect, ScriptMode, StatementKind,
};
use dbine_driver::{
    json_bytes, json_f64, json_i64, json_spatial_bytes, json_u64, kinds, Capabilities, ColumnInfo,
    ConnectionConfig, CreateTemplate, DbObject, DdlParts, DesignerSpec, Driver, DriverInfo, Error,
    Family, Field, FieldKind, Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result,
    ResultColumn, ScriptError, Session, TableSchema, TxState,
};
use duckdb::types::{TimeUnit, Value};
use duckdb::{AccessMode, Config, Connection, InterruptHandle};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

pub use loader::installed as library_installed;

/// The connection option (`"true"`) that never downloads DuckDB's library:
/// a connection made with it fails with `Error::Unsupported` unless the
/// library is loaded or on disk already ([`library_installed`]). The app
/// reads the local DuckDB's function catalog with it (its
/// `local_duckdb::config_without_download`), also through a driver host.
pub const NO_DOWNLOAD: &str = "no_download";

/// The connection option with where `INSTALL` downloads extensions from
/// (an http(s) address or a local folder), for a network that doesn't reach
/// DuckDB's own repository. Every session of the connection sets it first
/// ([`extension_repository_sql`]); empty, DuckDB's default.
pub const EXTENSION_REPOSITORY: &str = "extension_repository";

/// The Advanced tab's field for [`EXTENSION_REPOSITORY`].
fn extension_repository_field() -> Field {
    Field::new(
        EXTENSION_REPOSITORY,
        "Repositorio de extensiones",
        FieldKind::Text,
    )
    .placeholder("https://extensions.example.com")
    .help(
        "De dónde descarga DuckDB las extensiones (INSTALL, también las de la configuración al conectar): \
         una dirección http:// o https://, o una carpeta con su ruta completa. \
         Vacío: el de Configuración › General o, si ahí no hay ninguno, el de DuckDB.",
    )
    .advanced()
}

/// What [`EXTENSION_REPOSITORY`] must be.
const BAD_REPOSITORY: &str = "El repositorio de extensiones tiene que ser una dirección http:// o https://, o una carpeta con su ruta completa.";

/// Whether `v` is an http(s) address with a host, or an absolute local
/// path (`/…`, `C:\…`, `\\server\…`), with no control characters.
fn valid_repository(v: &str) -> bool {
    if v.chars().any(char::is_control) {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        return !host.is_empty() && !rest.contains(char::is_whitespace);
    }
    if v.contains("://") {
        return false;
    }
    let b = v.as_bytes();
    v.starts_with('/')
        || v.starts_with("\\\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

/// The statements that point `INSTALL` (and DuckDB's automatic installs)
/// at the connection's [`EXTENSION_REPOSITORY`], the value as an escaped
/// literal; `None` without one. A value that isn't an http(s) address or a
/// full path is a connect error.
pub fn extension_repository_sql(cfg: &ConnectionConfig) -> Result<Option<String>> {
    let Some(v) = cfg
        .option(EXTENSION_REPOSITORY)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return Ok(None);
    };
    if !valid_repository(v) {
        return Err(Error::Connect(BAD_REPOSITORY.into()));
    }
    let lit = format!("'{}'", v.replace('\'', "''"));
    Ok(Some(format!(
        "SET custom_extension_repository = {lit}; SET autoinstall_extension_repository = {lit};"
    )))
}

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(DuckDbDriver {
            info: info(),
            files: false,
        }),
        Arc::new(DuckDbDriver {
            info: files::info(),
            files: true,
        }),
    ]
}

fn info() -> DriverInfo {
    DriverInfo {
        tls: dbine_driver::TlsSupport::NotApplicable,
        tls_port: None,
        id: "duckdb",
        name: "DuckDB",
        family: Family::Analytical,
        language: Language::Sql,
        dialect: "standard",
        default_port: 0,
        fields: vec![
            Field::file("Archivo de la base")
                .placeholder("/ruta/datos.duckdb")
                .help("Vacío o :memory: abre una base en memoria.")
                .default_value(":memory:"),
            extension_repository_field(),
            Field::read_only(),
        ],
        databases_label: "Bases adjuntas",
        has_schemas: true,
        object_kinds: vec![
            ObjectKindInfo::tables(),
            ObjectKindInfo::views(),
            ObjectKindInfo::new(kinds::FUNCTION, "Macros", false, false, true),
            ObjectKindInfo::sequences(),
            ObjectKindInfo::types(),
        ],
    }
}

pub struct DuckDbDriver {
    info: DriverInfo,
    /// The "Archivos CSV / Parquet / JSON" preset: a folder of data files
    /// as views of an in-memory database.
    files: bool,
}

/// One open database per file; sessions clone connections from it.
struct Database {
    root: Mutex<Connection>,
}

/// The database for `key` (a file path, `:memory:`, or `files:<folder>`
/// for the files preset, which lives in memory).
fn open_database(key: &str, read_only: bool) -> Result<Arc<Database>> {
    let path = if key.starts_with("files:") {
        ":memory:"
    } else {
        key
    };
    static OPEN: OnceLock<Mutex<HashMap<String, Weak<Database>>>> = OnceLock::new();
    let mut open = OPEN
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| Error::State("caché de DuckDB envenenada".into()))?;
    open.retain(|_, w| w.strong_count() > 0);
    if let Some(db) = open.get(key).and_then(Weak::upgrade) {
        return Ok(db);
    }
    let conn = if path == ":memory:" {
        Connection::open_in_memory()
    } else {
        let mut config = Config::default();
        if read_only {
            config = config
                .access_mode(AccessMode::ReadOnly)
                .map_err(Error::connect)?;
        }
        Connection::open_with_flags(path, config)
    }
    .map_err(Error::connect)?;
    let db = Arc::new(Database {
        root: Mutex::new(conn),
    });
    open.insert(key.to_string(), Arc::downgrade(&db));
    Ok(db)
}

#[async_trait]
impl Driver for DuckDbDriver {
    /// Other databases as `db.table` / `db.schema.table` in one query.
    fn cross_database(&self) -> bool {
        self.info.id == "duckdb"
    }

    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn supports_explain(&self) -> bool {
        true
    }

    fn script_dialect(&self) -> ScriptDialect {
        dialect()
    }

    /// One statement per call on the tab's connection, which keeps its
    /// state (`USE`, `SET`, temp tables, variables, an open transaction).
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::PerStatement
    }

    /// The duckdb CLI goes on after an error unless `-bail`.
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults {
            continue_on_error: true,
            confirm_unsafe_dml: true,
        }
    }

    fn supports_manual_transactions(&self) -> bool {
        true
    }

    /// A "database" is an attached catalog: creating one attaches a new
    /// file next to the main one, dropping it detaches it and deletes the
    /// file.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            create_database: true,
            drop_database: true,
            foreign_keys: true,
            enforced_foreign_keys: true,
            monitor: true,
            database_properties: true,
            server_settings: true,
            // FLOAT[n] / DOUBLE[n] and vss's HNSW indexes; the files preset
            // reads vectors (Parquet's fixed-size lists) but creates nothing.
            vectors: !self.files,
            ..Default::default()
        }
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(schema::designer())
    }

    /// `SET GLOBAL`, `INSTALL` + `LOAD`, `UPDATE EXTENSIONS` (see [`settings`]).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(changes).map(dbine_driver::settings::terminated)
    }

    /// The contract's scripts, with a vector as `'[1,2.5]'` (cast to the
    /// column's `FLOAT[n]` on INSERT and UPDATE).
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        Ok(dbine_driver::ddl::insert_script_with(
            &schema::SCRIPTS,
            target.schema(),
            &target.name,
            columns,
            rows,
            100,
            &script_literal,
        ))
    }

    /// [`Driver::insert_script`], with MAP and STRUCT values as DuckDB's
    /// own literals.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        Ok(dbine_driver::ddl::insert_script_by_column(
            &schema::SCRIPTS,
            target.schema(),
            &target.name,
            &names,
            rows,
            100,
            &|i, v| match columns.get(i) {
                Some(c) => typed_literal(&c.type_name, v),
                None => script_literal(v),
            },
        ))
    }

    /// [`Driver::update_script`], with each value written for its column's
    /// type as the INSERTs write it (bytes loaded from a file as
    /// `from_hex('…')`, a MAP or STRUCT as its own literal…).
    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        let lit = |k: &str, v: &serde_json::Value| match column_type(types, k) {
            Some(c) => typed_literal(&c.type_name, v),
            None => script_literal(v),
        };
        let q = |c: &str| dbine_driver::sql::quote_ident(Quote::Double, c);
        let name = dbine_driver::sql::qualified_name(
            Quote::Double,
            target.schema().filter(|s| !s.is_empty()),
            &target.name,
        );
        Ok(changes
            .iter()
            .filter(|c| !c.set.is_empty())
            .map(|c| {
                let set: Vec<String> = c
                    .set
                    .iter()
                    .map(|(k, v)| format!("{} = {}", q(k), lit(k, v)))
                    .collect();
                let wh: Vec<String> = c
                    .key
                    .iter()
                    .map(|(k, v)| match v {
                        serde_json::Value::Null => format!("{} IS NULL", q(k)),
                        _ => format!("{} = {}", q(k), lit(k, v)),
                    })
                    .collect();
                if wh.is_empty() {
                    format!("UPDATE {name} SET {};", set.join(", "))
                } else {
                    format!(
                        "UPDATE {name} SET {} WHERE {};",
                        set.join(", "),
                        wh.join(" AND ")
                    )
                }
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        Ok(dbine_driver::ddl::update_script_with(
            Quote::Double,
            target.schema(),
            &target.name,
            changes,
            &script_literal,
        ))
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        Ok(dbine_driver::ddl::delete_script_with(
            Quote::Double,
            target.schema(),
            &target.name,
            keys,
            &script_literal,
        ))
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        schema::templates()
    }

    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(vector_search::search_spec())
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vector_search::search(target, req, &|q| self.filtered_browse(q, &req.filters))
    }

    /// A vector index on a column vss can't index (only `FLOAT[n]`) is
    /// refused here, with why, instead of DuckDB's binder error.
    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        if parts.indexes {
            schema::check_hnsw_columns(table).map_err(Error::Query)?;
        }
        Ok(schema::table_ddl(table, parts))
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    /// A BLOB the grid cut at 1 KiB, read whole by its row's key; the
    /// files preset's views have no key.
    fn supports_cell_value(&self) -> bool {
        !self.files
    }

    /// A whole `0x…` goes into a BLOB as `from_hex('…')` (see
    /// [`blob_literal`]); the files preset writes nothing.
    fn writes_binary_hex(&self) -> bool {
        !self.files
    }

    /// The ART indexes and keys, without counters (see [`index_usage`]);
    /// the files preset has no indexes.
    fn supports_index_usage(&self) -> bool {
        !self.files
    }

    /// `ANALYZE` of the tables a plan read ([`plan::refresh_statistics`]).
    /// The files preset's tables are views over the files, with no
    /// statistics of their own.
    fn supports_refresh_statistics(&self) -> bool {
        !self.files
    }

    fn refresh_statistics_script(&self, objects: &[String]) -> Result<dbine_driver::SyncScript> {
        if self.files {
            return Err(Error::Unsupported(
                "este motor no actualiza estadísticas desde el plan".into(),
            ));
        }
        Ok(plan::refresh_statistics(objects))
    }

    /// The files preset has nothing of its own to back up: its tables are
    /// views over the folder's files.
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        (!self.files).then(backup::spec)
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        if self.files {
            return Err(Error::Unsupported(
                "los datos ya son los archivos de la carpeta: se copian tal cual".into(),
            ));
        }
        backup::script(action)
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        for ch in changes {
            if let dbine_driver::TableChange::Create { table: t }
            | dbine_driver::TableChange::Alter { new: t, .. } = ch
            {
                schema::check_hnsw_columns(t).map_err(Error::Query)?;
            }
        }
        schema::sync_script(changes)
    }

    /// Tables, views and columns; views and macros that use them are
    /// rewritten by the app (see [`rename`]). Not on the files preset.
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        rename::spec(self.files)
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(self.files, req)
    }

    /// Schemas of the attached catalog the session `USE`s. DuckDB has no
    /// logins, so no owner and no grants. The files preset's database lives
    /// in memory and is rebuilt on each connection: nothing to keep there.
    fn schema_spec(&self) -> Option<dbine_driver::SchemaSpec> {
        (!self.files).then(|| dbine_driver::SchemaSpec {
            owner: false,
            owner_kinds: dbine_driver::SchemaOwnerKinds::Both,
            cascade: true,
            privileges: Vec::new(),
            grant_option: true,
        })
    }

    fn create_schema_script(
        &self,
        database: Option<&str>,
        name: &str,
        owner: Option<&str>,
    ) -> Result<String> {
        schema_guard(self.files, owner)?;
        Ok(format!("CREATE SCHEMA {}", schema_path(database, name)))
    }

    fn drop_schema_script(
        &self,
        database: Option<&str>,
        name: &str,
        cascade: bool,
    ) -> Result<String> {
        schema_guard(self.files, None)?;
        Ok(format!(
            "DROP SCHEMA {}{}",
            schema_path(database, name),
            if cascade { " CASCADE" } else { "" }
        ))
    }

    /// DuckDB's Appender, a transaction per commit window (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Notebook writes: a staging table next to the target loaded with the appender, then
    /// `UPDATE … FROM` / `INSERT … SELECT` in one transaction.
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// Only between sessions of one database instance (see [`transfer`]).
    fn supports_native_copy(&self, target: &str) -> bool {
        target == self.info.id
    }

    async fn copy_native(
        &self,
        source: &mut dyn Session,
        target: &mut dyn Session,
        spec: &dbine_driver::CopySpec,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::copy_native(source, target, spec, progress).await
    }

    /// `cfg.host` is the database file (empty or `:memory:` for an in-memory
    /// one; ignored with the `isolated` option, always a new in-memory one);
    /// `database` is an attached catalog to `USE`. With the
    /// [`NO_DOWNLOAD`] option, DuckDB's library is only loaded if it's on
    /// disk already: `Error::Unsupported` otherwise, nothing downloaded.
    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let repository = extension_repository_sql(cfg)?;
        if cfg.option(NO_DOWNLOAD) == Some("true") {
            loader::ensure_installed().await?;
        } else {
            loader::ensure().await?;
        }
        if self.files {
            return connect_files(cfg, repository).await;
        }
        let path = match cfg.host.trim() {
            "" => ":memory:".to_string(),
            p => p.to_string(),
        };
        let read_only = cfg.read_only;
        // `isolated`: an in-memory database of its own, shared with no other
        // session (a notebook's results, see the app's `notebook::local`).
        let isolated = cfg.option("isolated") == Some("true");
        let database = database.filter(|d| !d.is_empty()).map(str::to_string);
        let (db, conn, catalog) = blocking(move || {
            let db = if isolated {
                Arc::new(Database {
                    root: Mutex::new(Connection::open_in_memory().map_err(Error::connect)?),
                })
            } else {
                open_database(&path, read_only)?
            };
            let conn = db
                .root
                .lock()
                .map_err(|_| Error::State("conexión DuckDB envenenada".into()))?
                .try_clone()
                .map_err(Error::connect)?;
            // Before anything that may install an extension.
            if let Some(sql) = &repository {
                conn.execute_batch(sql).map_err(Error::connect)?;
            }
            if let Some(d) = &database {
                conn.execute_batch(&format!("USE {}", quote_ident(Quote::Double, d)))
                    .map_err(Error::query)?;
            }
            let catalog: String = conn
                .query_row("SELECT current_database()", [], |r| r.get(0))
                .map_err(Error::query)?;
            load_vss_for_hnsw(&conn, read_only);
            Ok((db, conn, catalog))
        })
        .await?;
        let interrupt = conn.interrupt_handle();
        Ok(Box::new(DuckDbSession {
            _db: db,
            conn: Arc::new(Mutex::new(conn)),
            interrupt,
            catalog,
            read_only,
            tx: Tx::default(),
        }))
    }
}

/// A value of an edit or insert script: a vector as `'[1,2.5]'`, the rest
/// as the contract's defaults write it.
fn script_literal(v: &serde_json::Value) -> String {
    vector::literal(v).unwrap_or_else(|| dbine_driver::ddl::sql_literal(&schema::SCRIPTS, v))
}

/// A value for a column of `type_name`, as the typed scripts write it: a
/// MAP or STRUCT as DuckDB's own literal, a TIMESTAMPTZ as UTC, bytes as
/// [`blob_literal`], the rest as [`script_literal`].
fn typed_literal(type_name: &str, v: &serde_json::Value) -> String {
    nested_literal(type_name, v)
        .or_else(|| utc_literal(type_name, v))
        .or_else(|| blob_literal(type_name, v))
        .unwrap_or_else(|| script_literal(v))
}

/// The column named `name` among `types` (the same spelling first, then
/// any case: DuckDB's names don't tell case apart).
fn column_type<'a>(
    types: &'a [dbine_driver::ResultColumn],
    name: &str,
) -> Option<&'a dbine_driver::ResultColumn> {
    types
        .iter()
        .find(|c| c.name == name)
        .or_else(|| types.iter().find(|c| c.name.eq_ignore_ascii_case(name)))
}

/// A whole `0x…` (a file loaded into the cell, or the bytes the results
/// gave) for a BLOB column (or one of its aliases) as `from_hex('…')`;
/// `None` for any other column or value (a value cut at 1 KiB included).
fn blob_literal(type_name: &str, v: &serde_json::Value) -> Option<String> {
    let hex = dbine_driver::json_bytes_hex(v)?;
    let t = type_name.trim().to_ascii_uppercase();
    matches!(t.as_str(), "BLOB" | "BYTEA" | "BINARY" | "VARBINARY")
        .then(|| format!("from_hex('{hex}')"))
}

/// A TIMESTAMPTZ value as a literal that says it's UTC: results give it
/// as UTC without an offset, which DuckDB would read in the session's time
/// zone (issue #240). Only a value shaped like a timestamp without an
/// offset gets it; any other text (`infinity`, one with its own offset, a
/// file's cell that isn't a timestamp at all) is `None`, and goes as the
/// usual escaped literal.
fn utc_literal(type_name: &str, v: &serde_json::Value) -> Option<String> {
    let ty = type_name.trim().to_ascii_uppercase();
    if ty != "TIMESTAMPTZ" && ty != "TIMESTAMP WITH TIME ZONE" {
        return None;
    }
    let s = v.as_str()?;
    if !is_plain_timestamp(s) {
        return None;
    }
    Some(format!("'{}+00'", s.replace('\'', "''")))
}

/// `2024-01-31 13:45:00[.ffffff]` (or with a `T`, a year of four digits or
/// more, maybe negative): digits, `-`, `:`, `.` and the one separator, and
/// nothing else.
fn is_plain_timestamp(s: &str) -> bool {
    fn digits(s: &str, n: Option<usize>) -> bool {
        !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) && n.is_none_or(|n| s.len() == n)
    }
    let Some((date, time)) = s.split_once([' ', 'T']) else {
        return false;
    };
    let date = date.strip_prefix('-').unwrap_or(date);
    let mut d = date.split('-');
    let (Some(y), Some(m), Some(day), None) = (d.next(), d.next(), d.next(), d.next()) else {
        return false;
    };
    let (clock, fraction) = match time.split_once('.') {
        Some((c, f)) => (c, Some(f)),
        None => (time, None),
    };
    let mut t = clock.split(':');
    let (Some(h), Some(min), Some(sec), None) = (t.next(), t.next(), t.next(), t.next()) else {
        return false;
    };
    digits(y, None)
        && y.len() >= 4
        && [m, day, h, min, sec].iter().all(|p| digits(p, Some(2)))
        && fraction.is_none_or(|f| digits(f, None))
}

/// A MAP or STRUCT column's value as DuckDB's own literal (`MAP {'k': 1}`,
/// `{'a': 1}`): results give them as JSON text, which DuckDB can't cast to
/// a MAP (issue #240). `None` for any other column, or a value that isn't
/// such JSON.
fn nested_literal(type_name: &str, v: &serde_json::Value) -> Option<String> {
    use serde_json::Value as J;
    let ty = type_name.trim_start().to_ascii_uppercase();
    let map = ty.starts_with("MAP(");
    if !map && !ty.starts_with("STRUCT(") {
        return None;
    }
    let parsed;
    let j = match v {
        J::String(s) => {
            parsed = serde_json::from_str::<J>(s).ok()?;
            &parsed
        }
        other => other,
    };
    fn lit(j: &J) -> String {
        match j {
            J::Null => "NULL".into(),
            J::Bool(b) => b.to_string(),
            J::Number(n) => n.to_string(),
            J::String(s) => format!("'{}'", s.replace('\'', "''")),
            J::Array(a) => format!("[{}]", a.iter().map(lit).collect::<Vec<_>>().join(", ")),
            J::Object(o) => format!(
                "{{{}}}",
                o.iter()
                    .map(|(k, v)| format!("'{}': {}", k.replace('\'', "''"), lit(v)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    match (map, j) {
        (true, J::Object(_)) => Some(format!("MAP {}", lit(j))),
        // Keys that aren't text come as `[key, value]` pairs.
        (true, J::Array(pairs)) => {
            let entries: Option<Vec<String>> = pairs
                .iter()
                .map(|p| match p {
                    J::Array(kv) if kv.len() == 2 => {
                        Some(format!("{}: {}", lit(&kv[0]), lit(&kv[1])))
                    }
                    _ => None,
                })
                .collect();
            Some(format!("MAP {{{}}}", entries?.join(", ")))
        }
        (false, J::Object(_)) => Some(lit(j)),
        _ => None,
    }
}

/// A database with HNSW indexes (the vss extension's) needs vss loaded to
/// change its tables: without it DuckDB keeps such an index unbound and
/// refuses every write to the table, and the DDL that recreates one (sync,
/// clone) fails. So a writable connection loads vss when it's installed on
/// this machine (DBine's HNSW DDL installs it, and DuckDB keeps it), with
/// HNSW's experimental persistence on, which a file with such an index
/// already uses. Nothing is downloaded here, and a read-only connection,
/// whose reads work without vss, loads nothing: a write that needs vss
/// says how to get it ([`VSS_MISSING`]).
fn load_vss_for_hnsw(conn: &Connection, read_only: bool) {
    if read_only {
        return;
    }
    let has: bool = conn
        .query_row(
            "SELECT count(*) > 0 FROM duckdb_indexes() WHERE sql ILIKE '%USING HNSW%'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !has {
        return;
    }
    match conn.execute_batch("LOAD vss") {
        Ok(()) => {
            let _ = conn.execute_batch(schema::HNSW_PERSISTENCE);
        }
        Err(e) => {
            tracing::info!("duckdb: the database has HNSW indexes and vss isn't installed: {e}")
        }
    }
}

/// What a write to a table with an HNSW index (or HNSW DDL) needs when vss
/// isn't loaded.
pub const VSS_MISSING: &str = "La tabla tiene un índice HNSW, de la extensión vss de DuckDB, que no está cargada: ejecutá INSTALL vss; LOAD vss; (la primera vez descarga la extensión) y volvé a intentarlo.";

/// DuckDB's error for an HNSW index without vss loaded, with
/// [`VSS_MISSING`] after it.
fn with_vss_hint(msg: String) -> String {
    let low = msg.to_ascii_lowercase();
    if low.contains("hnsw") && low.contains("index type") && !msg.contains(VSS_MISSING) {
        format!("{msg}\n{VSS_MISSING}")
    } else {
        msg
    }
}

/// A folder of data files: every file becomes a view (recreated on each
/// connection, so new files show up). With "Sólo este archivo", just that
/// file (its own in-memory database, apart from its folder's).
async fn connect_files(
    cfg: &ConnectionConfig,
    repository: Option<String>,
) -> Result<Box<dyn Session>> {
    let dir = files::folder(&cfg.host);
    if cfg.host.trim().is_empty() || !dir.is_dir() {
        return Err(Error::Connect(format!(
            "no existe la carpeta «{}»",
            dir.display()
        )));
    }
    let recursive = cfg.option("recursive") == Some("true");
    let file = (cfg.option(files::SINGLE) == Some("true"))
        .then(|| std::path::PathBuf::from(cfg.host.trim()));
    let (db, conn, catalog) = blocking(move || {
        let (found, key) = match &file {
            Some(f) => {
                if !f.is_file() {
                    return Err(Error::Connect(format!(
                        "no existe el archivo «{}»",
                        f.display()
                    )));
                }
                let one = files::single(f).ok_or_else(|| {
                    Error::Connect(format!("no es un archivo de datos: «{}»", f.display()))
                })?;
                (vec![one], format!("files:{}", f.display()))
            }
            None => (
                files::scan(&dir, recursive)
                    .map_err(|e| Error::Connect(format!("no se pudo leer la carpeta: {e}")))?,
                format!("files:{}", dir.display()),
            ),
        };
        let single = file.is_some();
        let db = open_database(&key, false)?;
        let conn = db
            .root
            .lock()
            .map_err(|_| Error::State("conexión DuckDB envenenada".into()))?
            .try_clone()
            .map_err(Error::connect)?;
        // Before the views: a workbook's needs the excel extension.
        if let Some(sql) = &repository {
            conn.execute_batch(sql).map_err(Error::connect)?;
        }
        conn.execute_batch(&files::session_sql(&dir))
            .map_err(Error::connect)?;
        for (name, path, format) in found {
            // A file DuckDB can't read (empty, corrupt…) is skipped; it can
            // still be queried by path to see the error. The one file of a
            // single-file connection is the point of it: its error is the
            // connection's.
            if let Err(e) = conn.execute_batch(&files::view_sql(&name, &path, format)) {
                if single {
                    return Err(Error::connect(e));
                }
                tracing::debug!("duckdb files: {}: {e}", path.display());
            }
        }
        let catalog: String = conn
            .query_row("SELECT current_database()", [], |r| r.get(0))
            .map_err(Error::query)?;
        Ok((db, conn, catalog))
    })
    .await?;
    let interrupt = conn.interrupt_handle();
    Ok(Box::new(DuckDbSession {
        _db: db,
        conn: Arc::new(Mutex::new(conn)),
        interrupt,
        catalog,
        read_only: cfg.read_only,
        tx: Tx::default(),
    }))
}

pub struct DuckDbSession {
    /// Keeps the database instance open while the session lives.
    _db: Arc<Database>,
    conn: Arc<Mutex<Connection>>,
    interrupt: Arc<InterruptHandle>,
    /// The attached database this session browses.
    catalog: String,
    /// Refuses attaching/detaching databases (and deleting their files)
    /// even when the session isn't wrapped by `ReadOnlySession`.
    read_only: bool,
    /// Its transaction, as the statements run left it (DuckDB doesn't say).
    tx: Tx,
}

/// A session's transaction. DuckDB's C API doesn't tell whether one is
/// open, and probing with `BEGIN` aborts an open one, so it's followed
/// statement by statement: `BEGIN`/`START` open it, `COMMIT`/`END`/
/// `ROLLBACK`/`ABORT` close it, and after an error inside one a harmless
/// `SELECT 1` tells whether DuckDB aborted it.
#[derive(Debug, Clone, Copy)]
struct Tx {
    /// Autocommit off: a statement that writes opens a transaction.
    manual: bool,
    state: TxState,
}

impl Default for Tx {
    fn default() -> Self {
        Self {
            manual: false,
            state: TxState::Idle,
        }
    }
}

/// DuckDB's script rules: PostgreSQL's parser (dollar quotes, `E'…'`,
/// nested comments).
fn dialect() -> ScriptDialect {
    ScriptDialect::postgres()
}

/// Whether a statement of `text` is a `USE` (the only one that switches
/// the session's catalog).
fn switches_catalog(text: &str) -> bool {
    let d = dialect();
    dbine_driver::sql::split_script(text, &d)
        .iter()
        .any(|s| dbine_driver::sql::leading_keyword(&s.text, &d).as_deref() == Some("use"))
}

async fn blocking<T, F>(f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    // A sink's run converts its cells whole on that thread too.
    let scope = dbine_driver::ValueScope::current();
    tokio::task::spawn_blocking(move || {
        let _scope = scope.enter();
        f()
    })
    .await
    .map_err(|e| Error::State(e.to_string()))?
}

impl DuckDbSession {
    /// `COMMIT` / `ROLLBACK` when a transaction is open (a failed one
    /// commits as a rollback).
    async fn end_transaction(&mut self, sql: &'static str) -> Result<()> {
        if self.tx.state == TxState::Idle {
            return Ok(());
        }
        let r = self
            .with(move |c| c.execute_batch(sql).map_err(duck_error))
            .await;
        if !matches!(r, Err(Error::Cancelled)) {
            self.tx.state = TxState::Idle;
        }
        r
    }

    async fn with<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        blocking(move || {
            let c = conn
                .lock()
                .map_err(|_| Error::State("conexión DuckDB envenenada".into()))?;
            f(&c)
        })
        .await
    }

    /// Rows of a catalog query with one string parameter per `?`.
    async fn strings(
        &self,
        sql: impl Into<String>,
        params: Vec<String>,
        ncols: usize,
    ) -> Result<Vec<Vec<Option<String>>>> {
        let sql = sql.into();
        self.with(move |c| {
            let mut stmt = c.prepare(&sql).map_err(Error::query)?;
            let rows = stmt
                .query_map(duckdb::params_from_iter(params.iter()), |r| {
                    (0..ncols)
                        .map(|i| r.get::<_, Option<String>>(i))
                        .collect::<duckdb::Result<Vec<_>>>()
                })
                .map_err(Error::query)?;
            rows.collect::<duckdb::Result<Vec<_>>>()
                .map_err(Error::query)
        })
        .await
    }

    fn params(&self, obj: &ObjectRef) -> Vec<String> {
        vec![
            self.catalog.clone(),
            obj.schema().unwrap_or("main").to_string(),
            obj.name.clone(),
        ]
    }

    /// `CREATE SEQUENCE` with the schema (the catalog's `sql` leaves it out).
    async fn sequence_definition(&self, obj: &ObjectRef) -> Result<Option<String>> {
        let rows = self
            .strings(
                "SELECT start_value::VARCHAR, increment_by::VARCHAR, min_value::VARCHAR, max_value::VARCHAR, cycle::VARCHAR
                 FROM duckdb_sequences() WHERE database_name = ?1 AND schema_name = ?2 AND sequence_name = ?3",
                self.params(obj),
                5,
            )
            .await?;
        Ok(rows.into_iter().next().map(|r| {
            let v = |i: usize| r[i].clone().unwrap_or_default();
            schema::sequence_sql(
                obj.schema().unwrap_or("main"),
                &obj.name,
                &v(0),
                &v(1),
                &v(2),
                &v(3),
                v(4) == "true",
            )
        }))
    }

    /// `CREATE TYPE … AS <type>`: what the type stands for, as `typeof`
    /// spells it (ENUM labels, STRUCT fields…).
    async fn type_definition(&self, obj: &ObjectRef) -> Result<Option<String>> {
        let exists = self
            .strings(
                "SELECT type_name FROM duckdb_types() WHERE database_name = ?1 AND schema_name = ?2 AND type_name = ?3 AND NOT internal",
                self.params(obj),
                1,
            )
            .await?;
        if exists.is_empty() {
            return Ok(None);
        }
        let name = dbine_driver::sql::qualified_name(
            Quote::Double,
            Some(obj.schema().unwrap_or("main")),
            &obj.name,
        );
        let catalog = quote_ident(Quote::Double, &self.catalog);
        let sql = format!("SELECT typeof(CAST(NULL AS {catalog}.{name}))");
        let ty: Option<String> = self
            .with(move |c| c.query_row(&sql, [], |r| r.get(0)).map_err(Error::query))
            .await?;
        Ok(ty.map(|t| format!("CREATE TYPE {name} AS {t};")))
    }
}

/// Why the process list and cancelling don't apply, in Spanish (for the
/// error and the docs).
const NO_PROCESSES: &str = "DuckDB es una base embebida: no hay un servidor con sesiones de otros clientes que listar ni consultas ajenas que cancelar";

/// The catalog's `ENUM` types: schema and name.
const ENUM_TYPES: &str = "SELECT schema_name, type_name FROM duckdb_types()
     WHERE logical_type = 'ENUM' AND database_name = ?1 ORDER BY 1, 2";

impl DuckDbSession {
    /// Each enumerated column's values: an inline `ENUM('a', 'b')` spells
    /// them in its type; a column of a `CREATE TYPE … AS ENUM` names its
    /// type, whose values `enum_range` gives (read once per type in use).
    /// A failed read leaves the column without values.
    async fn attach_enum_values(&self, tables: &mut [TableSchema]) {
        let mut user_types: Vec<(String, String)> = Vec::new();
        let mut needs_types = false;
        for c in tables.iter_mut().flat_map(|t| t.columns.iter_mut()) {
            c.enum_values = dbine_driver::enum_values_of_type(&c.data_type);
            needs_types |= c.enum_values.is_none() && !c.data_type.contains(['(', '[']);
        }
        if needs_types {
            match self
                .strings(ENUM_TYPES, vec![self.catalog.clone()], 2)
                .await
            {
                Ok(rows) => {
                    user_types = rows
                        .into_iter()
                        .filter_map(|r| Some((r.first()?.clone()?, r.get(1)?.clone()?)))
                        .collect();
                }
                Err(e) => tracing::debug!("duckdb: enum types not read: {e}"),
            }
        }
        let mut values: std::collections::HashMap<(String, String), Option<Vec<String>>> =
            std::collections::HashMap::new();
        for t in tables.iter_mut() {
            for c in t.columns.iter_mut().filter(|c| c.enum_values.is_none()) {
                let named = |(s, n): &&(String, String)| {
                    c.data_type == *n || c.data_type == format!("{s}.{n}")
                };
                let Some(ty) = user_types.iter().find(named).cloned() else {
                    continue;
                };
                if !values.contains_key(&ty) {
                    let sql = format!(
                        "SELECT unnest(enum_range(NULL::{}.{}))::VARCHAR",
                        quote_ident(Quote::Double, &ty.0),
                        quote_ident(Quote::Double, &ty.1)
                    );
                    let read = match self.strings(sql, Vec::new(), 1).await {
                        Ok(rows) => rows
                            .into_iter()
                            .map(|r| r.into_iter().next().flatten())
                            .collect::<Option<Vec<String>>>(),
                        Err(e) => {
                            tracing::debug!("duckdb: values of {}.{} not read: {e}", ty.0, ty.1);
                            None
                        }
                    };
                    values.insert(ty.clone(), read);
                }
                c.enum_values = values.get(&ty).cloned().flatten();
            }
        }
    }
}

#[async_trait]
impl Session for DuckDbSession {
    /// "Verificar sintaxis": each query and DML statement is prepared alone
    /// (`prepare_single`: a text DuckDB reads as several statements is left
    /// unchecked, none of it run), never executed. DDL isn't sent.
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        use dbine_driver::syntax::{issue_from, units_to_check};
        let d = dialect();
        let units = split_script(sql, &d);
        let todo: Vec<(usize, String)> = units_to_check(&units, &d, CHECKED)
            .into_iter()
            .map(|(i, u)| (i, u.text.clone()))
            .collect();
        self.with(move |c| {
            let mut report = dbine_driver::SyntaxReport::default();
            let deadline = dbine_driver::syntax::Deadline::start();
            for (i, text) in &todo {
                if !report.in_time(deadline, *i) {
                    continue;
                }
                let issue = match c.prepare_single(text) {
                    Ok(Some(_)) => None,
                    Ok(None) => continue,
                    Err(e) => issue_from(*i, text, 0, statement_error(e, text, 0), is_syntax)?,
                };
                report.parsed(*i, issue);
            }
            Ok(report)
        })
        .await
    }

    async fn server_version(&mut self) -> Result<String> {
        let v = self.with(|c| c.version().map_err(Error::query)).await?;
        Ok(format!("DuckDB {v}"))
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let rows = self
            .strings("SELECT database_name FROM duckdb_databases() WHERE NOT internal ORDER BY database_name", vec![], 1)
            .await?;
        Ok(rows.into_iter().filter_map(|mut r| r.remove(0)).collect())
    }

    /// `duckdb_functions()`: the built-ins of this DuckDB with their
    /// descriptions, the loaded extensions' functions and the macros of the
    /// open database, plus the window functions (see [`functions`]).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        let catalog = self.catalog.clone();
        self.with(move |c| {
            let version = c.version().map_err(Error::query)?;
            let mut stmt = c.prepare(functions::LIST).map_err(Error::query)?;
            let text = |v: Value| match v {
                Value::Text(s) => s,
                _ => String::new(),
            };
            let list = |v: Value| match v {
                Value::List(items) | Value::Array(items) => items.into_iter().map(text).collect(),
                _ => Vec::new(),
            };
            let rows = stmt
                .query_map([&catalog], |r| {
                    Ok(functions::Row {
                        schema: text(r.get(0)?),
                        name: text(r.get(1)?),
                        kind: text(r.get(2)?),
                        description: text(r.get(3)?),
                        returns: text(r.get(4)?),
                        params: list(r.get(5)?),
                        types: list(r.get(6)?),
                        varargs: text(r.get(7)?),
                        internal: r.get::<_, Option<bool>>(8)?.unwrap_or(true),
                    })
                })
                .map_err(Error::query)?
                .collect::<duckdb::Result<Vec<_>>>()
                .map_err(Error::query)?;
            Ok(functions::catalog(&rows, &version))
        })
        .await
    }

    /// A user macro's parameters from `duckdb_functions()` (see
    /// [`functions`]).
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        let args = [
            self.catalog.clone(),
            routine.schema().unwrap_or("").to_string(),
            routine.name.clone(),
        ];
        self.with(move |c| {
            let mut stmt = c.prepare(functions::ROUTINE).map_err(Error::query)?;
            let text = |v: Value| match v {
                Value::Text(s) => s,
                _ => String::new(),
            };
            let list = |v: Value| match v {
                Value::List(items) | Value::Array(items) => items.into_iter().map(text).collect(),
                _ => Vec::new(),
            };
            let rows = stmt
                .query_map(args, |r| {
                    Ok(functions::Row {
                        params: list(r.get(0)?),
                        types: list(r.get(1)?),
                        returns: text(r.get(2)?),
                        ..Default::default()
                    })
                })
                .map_err(Error::query)?
                .collect::<duckdb::Result<Vec<_>>>()
                .map_err(Error::query)?;
            Ok(rows.iter().map(functions::macro_signature).collect())
        })
        .await
    }

    /// Tables, views, macros, sequences and types of the open database, by
    /// schema, name and kind ([`objects_page::list_sql`]).
    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let rows = self
            .strings(objects_page::list_sql(), vec![self.catalog.clone()], 3)
            .await?;
        Ok(rows.into_iter().map(objects_page::object).collect())
    }

    /// One query on the catalog functions per page ([`objects_page`]).
    async fn list_objects_page(
        &mut self,
        query: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        let Some(page) = objects_page::page_query(&self.catalog, query) else {
            return Ok(dbine_driver::ObjectPage::default());
        };
        let rows = self
            .strings(page.sql.clone(), page.params.clone(), 3)
            .await?;
        Ok(page.page(rows))
    }

    /// Every schema of the open database, so an empty one (just made with
    /// "Nuevo esquema…") shows too. DuckDB's own (`information_schema`,
    /// `pg_catalog`) live in the `system` catalog, not here.
    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        let rows = self
            .strings(
                "SELECT schema_name FROM duckdb_schemas() WHERE database_name = ?1 ORDER BY 1",
                vec![self.catalog.clone()],
                1,
            )
            .await?;
        Ok(Some(
            rows.into_iter()
                .filter_map(|mut r| r.remove(0))
                .map(|name| dbine_driver::SchemaInfo {
                    name,
                    system: false,
                })
                .collect(),
        ))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let rows = self
            .strings(
                "SELECT c.column_name, c.data_type, c.is_nullable::VARCHAR, c.column_default,
                        (c.column_name IN (SELECT unnest(k.constraint_column_names) FROM duckdb_constraints() k
                          WHERE k.database_name = ?1 AND k.schema_name = ?2 AND k.table_name = ?3
                            AND k.constraint_type = 'PRIMARY KEY'))::VARCHAR
                 FROM duckdb_columns() c
                 WHERE c.database_name = ?1 AND c.schema_name = ?2 AND c.table_name = ?3
                 ORDER BY c.column_index",
                self.params(obj),
                5,
            )
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let default_value = r[3].clone();
                ColumnInfo {
                    name: r[0].clone().unwrap_or_default(),
                    data_type: r[1].clone().unwrap_or_default(),
                    nullable: r[2].as_deref() == Some("true"),
                    primary_key: r[4].as_deref() == Some("true"),
                    auto_increment: default_value
                        .as_deref()
                        .is_some_and(|d| d.starts_with("nextval(")),
                    default_value,
                }
            })
            .collect())
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        match obj.kind.as_str() {
            kinds::SEQUENCE => return self.sequence_definition(obj).await,
            kinds::TYPE => return self.type_definition(obj).await,
            _ => {}
        }
        let sql = match obj.kind.as_str() {
            kinds::TABLE => {
                "SELECT sql FROM duckdb_tables() WHERE database_name = ?1 AND schema_name = ?2 AND table_name = ?3"
            }
            kinds::VIEW => "SELECT sql FROM duckdb_views() WHERE database_name = ?1 AND schema_name = ?2 AND view_name = ?3",
            kinds::FUNCTION => {
                "SELECT 'CREATE MACRO ' || ?2 || '.' || function_name || '(' || array_to_string(parameters, ', ') || ') AS '
                        || CASE WHEN function_type = 'table_macro' THEN 'TABLE ' ELSE '' END || macro_definition || ';'
                 FROM duckdb_functions()
                 WHERE database_name = ?1 AND schema_name = ?2 AND function_name = ?3 AND NOT internal
                   AND function_type IN ('macro', 'table_macro')"
            }
            _ => return Ok(None),
        };
        let rows = self.strings(sql, self.params(obj), 1).await?;
        let defs: Vec<String> = rows.into_iter().filter_map(|mut r| r.remove(0)).collect();
        Ok((!defs.is_empty()).then(|| defs.join("\n\n")))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        select_top(Quote::Double, Limit::Limit, obj.schema(), &obj.name, limit)
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let text = text.to_string();
        let fork = out.fork();
        let mut tx = self.tx;
        let catalog = self.catalog.clone();
        let (mut local, res, tx) = self
            .with(move |c| {
                let mut local = fork;
                let res = run_script_tx(c, &text, max_rows, &mut tx, &mut local);
                // `USE other` switches the catalog: the tab follows it.
                if switches_catalog(&text) {
                    if let Ok(now) =
                        c.query_row("SELECT current_database()", [], |r| r.get::<_, String>(0))
                    {
                        if now != catalog {
                            local.database = Some(now);
                        }
                    }
                }
                Ok((local, res, tx))
            })
            .await?;
        self.tx = tx;
        if let Some(db) = local.database.take() {
            self.catalog = db.clone();
            local.database = Some(db);
        }
        out.merge(local);
        res
    }

    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        Ok(Some(self.tx.state))
    }

    /// Off: the next statement that writes opens a transaction, which stays
    /// open until Commit / Rollback. On: one still open is committed (the
    /// UI asks Commit / Rollback first), so later statements don't join it.
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on {
            self.end_transaction("COMMIT").await?;
        }
        self.tx.manual = !on;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.end_transaction("COMMIT").await
    }

    async fn rollback(&mut self) -> Result<()> {
        self.end_transaction("ROLLBACK").await
    }

    /// Plans per statement. Estimated: `EXPLAIN (FORMAT JSON)`, nothing
    /// runs. Actual: each statement runs as with `execute`; a read then
    /// runs again under `EXPLAIN (ANALYZE, FORMAT JSON)` for its figures,
    /// while a write gets its estimated plan before running (EXPLAIN
    /// ANALYZE would apply it twice).
    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let text = text.to_string();
        let fork = out.fork();
        let (local, res) = self
            .with(move |c| {
                let mut local = fork;
                let res = explain_script(c, &text, analyze, max_rows, &mut local);
                Ok((local, res))
            })
            .await?;
        out.merge(local);
        res
    }

    /// Embedded: no server, so no other sessions to list or stop.
    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        Err(Error::Unsupported(NO_PROCESSES.into()))
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        Err(Error::Unsupported(NO_PROCESSES.into()))
    }

    /// Facts only: DuckDB keeps no settings per database (see [`properties`]).
    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.properties(database).await
    }

    /// The instance's `duckdb_settings()` and extensions, and the attached
    /// database's own facts (see [`settings`]). Catalog reads only.
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        let mut out = dbine_driver::ServerSettings::default();
        if let Some(r) = self
            .strings(settings::VERSION_SQL, Vec::new(), 3)
            .await?
            .first()
        {
            out.version = settings::version(r);
        }
        let rows = match self.strings(settings::SETTINGS_SQL, Vec::new(), 5).await {
            Ok(rows) => rows,
            Err(_) => {
                self.strings(settings::SETTINGS_SQL_OLD, Vec::new(), 5)
                    .await?
            }
        };
        out.settings = rows.iter().filter_map(|r| settings::setting(r)).collect();
        let rows = match self.strings(settings::EXTENSIONS_SQL, Vec::new(), 4).await {
            Ok(rows) => rows,
            Err(_) => {
                self.strings(settings::EXTENSIONS_SQL_OLD, Vec::new(), 4)
                    .await?
            }
        };
        out.extensions = rows.iter().filter_map(|r| settings::extension(r)).collect();
        if let Some(db) = database.filter(|d| !d.is_empty()) {
            match self
                .strings(settings::database_sql(db), Vec::new(), 4)
                .await
            {
                Ok(rows) => {
                    if let Some(r) = rows.first() {
                        out.settings.extend(settings::database(r));
                    }
                }
                Err(e) => out
                    .notes
                    .push(format!("No se pudieron leer las opciones de la base: {e}")),
            }
        }
        Ok(out)
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        // The registry's weak reference doesn't count: the others are sessions.
        let sessions = Arc::strong_count(&self._db);
        self.with(move |c| Ok(monitor::snapshot(c, sessions))).await
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let h = self.interrupt.clone();
        Some(Arc::new(move || h.interrupt()))
    }

    /// `estimated_size` from the catalog (see [`stats`]).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        Ok(stats::row_estimates(
            self.strings(stats::ROWS, vec![self.catalog.clone()], 3)
                .await?,
        ))
    }

    /// `COMMENT ON` views, macros, sequences and types (see [`stats`]).
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(stats::object_comments(
            self.strings(stats::COMMENTS, vec![self.catalog.clone()], 4)
                .await?,
        ))
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let db = vec![self.catalog.clone()];
        let tables = self
            .strings(
                "SELECT schema_name, table_name, comment FROM duckdb_tables()
                 WHERE database_name = ?1 AND NOT internal AND NOT temporary ORDER BY 1, 2",
                db.clone(),
                3,
            )
            .await?;
        let columns = self
            .strings(
                "SELECT schema_name, table_name, column_name, data_type, is_nullable::VARCHAR, column_default, comment
                 FROM duckdb_columns() WHERE database_name = ?1 AND NOT internal ORDER BY 1, 2, column_index",
                db.clone(),
                7,
            )
            .await?;
        let constraints = self
            .strings(
                "SELECT schema_name, table_name, constraint_type, constraint_name,
                        array_to_string(constraint_column_names, chr(31)), referenced_table,
                        array_to_string(referenced_column_names, chr(31)), expression
                 FROM duckdb_constraints()
                 WHERE database_name = ?1 AND constraint_type IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY', 'CHECK')
                 ORDER BY 1, 2, constraint_index",
                db.clone(),
                8,
            )
            .await?;
        let indexes = self
            .strings(
                "SELECT schema_name, table_name, index_name, is_unique::VARCHAR, expressions::VARCHAR, sql
                 FROM duckdb_indexes() WHERE database_name = ?1 AND NOT is_primary ORDER BY 1, 2, 3",
                db.clone(),
                6,
            )
            .await?;
        // Without vss loaded (a read-only connection) the pragma doesn't
        // exist, and is not called (an error would end the user's open
        // transaction): those indexes keep no distance, as before.
        let hnsw = if schema::hnsw_info_needed(&indexes)
            && self
                .strings(schema::HNSW_INFO_EXISTS, Vec::new(), 1)
                .await?
                .first()
                .is_some_and(|r| r.first().cloned().flatten().as_deref() == Some("true"))
        {
            self.strings(schema::HNSW_INFO, db, 4).await?
        } else {
            Vec::new()
        };
        let mut tables = schema::assemble(schema::Catalog {
            tables,
            columns,
            constraints,
            indexes,
            hnsw,
        });
        self.attach_enum_values(&mut tables).await;
        Ok(tables)
    }

    /// The cell editor's foreign-key list: `ILIKE … ESCAPE '!'`, the search
    /// one standard string literal.
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<dbine_driver::LookupRow>> {
        use dbine_driver::lookup::{lookup_statement, run_lookup, Contains, LookupStyle};
        let style = LookupStyle {
            quote: dbine_driver::sql::Quote::Double,
            limit: dbine_driver::aggregate::RowLimit::Limit,
            contains: Contains::Ilike,
        };
        let from = dbine_driver::sql::qualified_name(style.quote, table.schema(), &table.name);
        let statement = lookup_statement(&style, &from, key_columns, label_column, search, limit)?;
        run_lookup(
            self,
            &statement,
            &dbine_driver::params::standard_string,
            key_columns,
            label_column,
        )
        .await
    }

    /// One cell by its row's key (see [`dbine_driver::cell`]), the key as
    /// the update script's literals; the BLOB is converted on the
    /// connection's thread under the viewer's limit (`ValueScope`).
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        let table = dbine_driver::cell::table_sql(Quote::Double, &req.table);
        dbine_driver::cell::sql_cell_value(self, req, Quote::Double, &table, &|c, v| {
            Ok(match column_type(&req.types, c) {
                Some(t) => typed_literal(&t.type_name, v),
                None => script_literal(v),
            })
        })
        .await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        let tables = self.database_schema().await?;
        let found = tables.iter().find(|t| {
            t.name == table.name
                && (table.schema().is_none() || t.schema.as_deref() == table.schema())
        });
        Ok(Some(index_usage::report(found)))
    }

    /// Attaches `<dir of the main file>/<name>.duckdb` (a new in-memory
    /// catalog when the main database is in memory).
    async fn create_database(&mut self, name: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden crear bases.".into(),
            ));
        }
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(Error::Query("falta el nombre de la base".into()));
        }
        let main_path = self
            .strings(
                "SELECT path FROM duckdb_databases() WHERE database_name = current_database()",
                vec![],
                1,
            )
            .await?
            .into_iter()
            .next()
            .and_then(|mut r| r.remove(0))
            .filter(|p| !p.is_empty() && p != ":memory:");
        let target = match main_path {
            Some(p) => {
                let dir = std::path::Path::new(&p)
                    .parent()
                    .map(|d| d.to_path_buf())
                    .unwrap_or_default();
                let file = dir.join(format!("{name}.duckdb"));
                if file.exists() {
                    return Err(Error::Query(format!(
                        "ya existe el archivo {}",
                        file.display()
                    )));
                }
                file.to_string_lossy().to_string()
            }
            None => ":memory:".to_string(),
        };
        let sql = format!(
            "ATTACH '{}' AS {}",
            target.replace('\'', "''"),
            quote_ident(Quote::Double, &name)
        );
        self.with(move |c| c.execute_batch(&sql).map_err(Error::query))
            .await
    }

    /// Detaches the catalog and deletes its file (and WAL).
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden borrar bases.".into(),
            ));
        }
        if name == self.catalog {
            return Err(Error::Query(
                "no se puede borrar la base de esta sesión".into(),
            ));
        }
        let rows = self
            .strings(
                "SELECT path, (database_name = (SELECT database_name FROM duckdb_databases() WHERE NOT internal
                                                ORDER BY database_oid LIMIT 1))::VARCHAR
                 FROM duckdb_databases() WHERE database_name = ?1 AND NOT internal",
                vec![name.to_string()],
                2,
            )
            .await?;
        let Some(row) = rows.into_iter().next() else {
            return Err(Error::Query(format!("no existe la base {name}")));
        };
        if row[1].as_deref() == Some("true") {
            return Err(Error::Query(
                "no se puede borrar la base principal: es el archivo de la conexión".into(),
            ));
        }
        let sql = format!("DETACH DATABASE {}", quote_ident(Quote::Double, name));
        self.with(move |c| c.execute_batch(&sql).map_err(Error::query))
            .await?;
        if let Some(p) = row[0].clone().filter(|p| !p.is_empty() && p != ":memory:") {
            std::fs::remove_file(&p).map_err(|e| {
                Error::Query(format!("se desadjuntó, pero no se pudo borrar {p}: {e}"))
            })?;
            let _ = std::fs::remove_file(format!("{p}.wal"));
        }
        Ok(())
    }

    /// Typed cells read by column type, streaming (see [`transfer`]).
    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        let spec = spec.clone();
        let catalog = self.catalog.clone();
        self.with(move |c| transfer::read(c, &catalog, &spec, &sink))
            .await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        _columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        transfer::bulk_load(self, spec, source, progress).await
    }

    /// See `Driver::write_modes` (`dbine_driver::write`).
    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        dbine_driver::write::staged_write(
            self,
            dbine_driver::write::StageFlavor::DuckDb,
            spec,
            columns,
            source,
            progress,
            true,
        )
        .await
    }

    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
    }

    /// No logins: only a read-only database stops the writes (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        let database = database.map(str::to_string);
        self.with(move |c| Ok(permissions::check(c, database.as_deref())))
            .await
    }
}

/// What "Nuevo esquema…" / "Borrar esquema…" can't do in DuckDB.
/// `"catalog"."schema"`: the catalog the explorer menu was opened on, so the
/// script lands there whatever the session `USE`s (a bare name without it).
fn schema_path(database: Option<&str>, name: &str) -> String {
    match database {
        Some(d) => format!(
            "{}.{}",
            quote_ident(Quote::Double, d),
            quote_ident(Quote::Double, name)
        ),
        None => quote_ident(Quote::Double, name),
    }
}

fn schema_guard(files: bool, owner: Option<&str>) -> Result<()> {
    if files {
        return Err(Error::Unsupported(
            "la base de una carpeta de archivos vive en memoria: sus esquemas no se guardan".into(),
        ));
    }
    if owner.is_some() {
        return Err(Error::Unsupported(
            "DuckDB no tiene usuarios: sus esquemas no tienen dueño".into(),
        ));
    }
    Ok(())
}

/// Statements that always return a result set.
const QUERIES: &[&str] = &[
    "select",
    "with",
    "from",
    "values",
    "table",
    "show",
    "describe",
    "desc",
    "summarize",
    "pragma",
    "explain",
    "call",
    "pivot",
    "unpivot",
];

fn first_keyword(stmt: &str) -> String {
    leading_keyword(stmt, &dialect()).unwrap_or_default()
}

/// The statements of a script, comments dropped (for plans).
fn split_statements(sql: &str) -> Vec<String> {
    let d = dialect();
    split_script(sql, &d)
        .into_iter()
        .filter(|s| s.kind != StatementKind::ClientCommand)
        .map(|s| strip_comments(&s.text, &d, false).trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Words that never open a transaction in manual mode: reads, transaction
/// control, and what DuckDB refuses inside one.
const NO_TRANSACTION: &[&str] = &[
    "select",
    "with",
    "from",
    "values",
    "table",
    "show",
    "describe",
    "desc",
    "summarize",
    "explain",
    "pivot",
    "unpivot",
    "begin",
    "start",
    "commit",
    "end",
    "rollback",
    "abort",
    "use",
    "set",
    "reset",
    "pragma",
    "checkpoint",
    "vacuum",
    "attach",
    "detach",
    "load",
    "install",
    "prepare",
    "deallocate",
];

/// What "Verificar sintaxis" prepares: queries (FROM-first ones too) and
/// DML. DDL is never sent.
pub(crate) const CHECKED: &[&str] = &[
    "select", "with", "from", "values", "pivot", "unpivot", "insert", "update", "delete", "merge",
];

/// A syntax error: DuckDB's `Parser Error` class.
pub(crate) fn is_syntax(e: &ScriptError) -> bool {
    e.code.as_deref() == Some("Parser")
}

/// A failed statement: DuckDB's error class as the code ("Parser",
/// "Catalog", "Constraint"…) and, from its `LINE n:` excerpt, the line and
/// the position of the caret. `base`: where the statement starts in `script`.
fn statement_error(e: duckdb::Error, script: &str, base: usize) -> Error {
    let err = duck_error(e);
    let Error::Query(msg) = err else { return err };
    let mut se = ScriptError::new(msg.clone());
    if let Some((class, _)) = msg.split_once(" Error: ") {
        if !class.is_empty() && class.chars().all(|c| c.is_ascii_alphanumeric()) {
            se = se.with_code(class);
        }
    }
    let base_line = script[..base].matches('\n').count() as u32;
    let mut lines = msg.lines();
    while let Some(l) = lines.next() {
        let Some((n, shown)) = l.strip_prefix("LINE ").and_then(|r| r.split_once(": ")) else {
            continue;
        };
        let Ok(n) = n.parse::<u32>() else { continue };
        se = se.at_line(base_line + n);
        // The caret's column, when the excerpt is the line itself (DuckDB
        // cuts long lines).
        let prefix = l.len() - shown.len();
        let caret = lines
            .next()
            .and_then(|c| c.find('^'))
            .and_then(|c| c.checked_sub(prefix));
        let line_start = script[base..]
            .split_inclusive('\n')
            .take(n as usize - 1)
            .map(str::len)
            .sum::<usize>()
            + base;
        let actual = script[line_start..].lines().next().unwrap_or("");
        if let Some(col) =
            caret.filter(|&c| actual.starts_with(shown.trim_end()) && c <= actual.len())
        {
            se = se.at_offset(line_start + col);
        }
        break;
    }
    se.into()
}

fn run_script(c: &Connection, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
    run_script_tx(c, sql, max_rows, &mut Tx::default(), out)
}

/// Run every statement of `sql`, following the session's transaction (see
/// [`Tx`]).
fn run_script_tx(
    c: &Connection,
    sql: &str,
    max_rows: usize,
    tx: &mut Tx,
    out: &mut QueryOutcome,
) -> Result<()> {
    for unit in split_script(sql, &dialect())
        .into_iter()
        .filter(|s| s.kind != StatementKind::ClientCommand)
    {
        let kw = first_keyword(&unit.text);
        if tx.manual
            && tx.state == TxState::Idle
            && !kw.is_empty()
            && !NO_TRANSACTION.contains(&kw.as_str())
        {
            c.execute_batch("BEGIN TRANSACTION").map_err(duck_error)?;
            tx.state = TxState::Open;
        }
        let before = out.results.len();
        let r = run_statement(c, &unit.text, &kw, max_rows, out)
            .map_err(|e| statement_error(e, sql, unit.start));
        // A query cancelled or failed mid-way leaves no empty grid.
        if r.is_err()
            && out.results.len() > before
            && out.results[before..]
                .iter()
                .all(|r| r.total_rows == 0 && r.rows_affected.is_none())
        {
            out.results.truncate(before);
        }
        match (&r, kw.as_str()) {
            (Ok(()), "begin" | "start") => tx.state = TxState::Open,
            (_, "commit" | "end" | "rollback" | "abort") => tx.state = TxState::Idle,
            (Err(Error::Cancelled), _) => {}
            // An error that leaves the connection unable to run SQL aborted
            // the transaction. DuckDB 2.0 does that for catalog errors as
            // well as execution errors; a parser error still does not.
            (Err(_), _) if tx.state == TxState::Open && c.execute_batch("SELECT 1").is_err() => {
                tx.state = TxState::Failed;
            }
            _ => {}
        }
        r?;
    }
    Ok(())
}

fn run_statement(
    c: &Connection,
    stmt_sql: &str,
    kw: &str,
    max_rows: usize,
    out: &mut QueryOutcome,
) -> duckdb::Result<()> {
    {
        let mut stmt = c.prepare(stmt_sql)?;
        let changed = stmt.execute([])?;
        let names = stmt.column_names();
        // DML without RETURNING and DDL come back as a lone "Count" (or
        // "Success") column, or no columns at all.
        let status_only = names.is_empty()
            || (names.len() == 1 && (names[0] == "Count" || names[0] == "Success"));
        if status_only && !QUERIES.contains(&kw) {
            out.push_affected(changed as u64);
            return Ok(());
        }
        // FLOAT[n] and DOUBLE[n] are vectors: their full type and their
        // cells as vector text.
        let vectors: Vec<Option<String>> = (0..names.len())
            .map(|i| vector::result_type(&stmt.column_type(i)))
            .collect();
        let types: Vec<String> = (0..names.len())
            .map(|i| vectors[i].clone().unwrap_or_else(|| type_name(&stmt, i)))
            .collect();
        out.begin_result(
            names
                .into_iter()
                .zip(types)
                .map(|(name, type_name)| {
                    let meta = vector::meta(&type_name);
                    let col = ResultColumn::new(name, type_name);
                    match meta {
                        Some(m) => col.with_vector(m),
                        None => col,
                    }
                })
                .collect(),
        );
        let n = stmt.column_count();
        // The result is materialized: its row count is the exact total for
        // free, so only the rows kept are read and converted.
        let total = stmt.row_count() as u64;
        let mut rows = stmt.raw_query();
        loop {
            if !out.wants_row(max_rows) {
                count_rest(&mut rows, total, out)?;
                break;
            }
            let Some(row) = rows.next()? else { break };
            out.push_row(
                (0..n)
                    .map(|i| {
                        let v = row.get_ref_unwrap(i).to_owned();
                        match vectors[i].as_ref().and_then(|_| vector::cell(&v)) {
                            Some(c) => c,
                            None => cell(v),
                        }
                    })
                    .collect(),
                max_rows,
            );
        }
    }
    Ok(())
}

/// The rows of a result past the cap: none is read when the result's own
/// count (`total`) covers them, so the total stays exact without a
/// "5.000+". Should the count fall short, the rest is counted row by row,
/// never converted.
fn count_rest(
    rows: &mut duckdb::Rows<'_>,
    total: u64,
    out: &mut QueryOutcome,
) -> duckdb::Result<()> {
    let r = out.results.last_mut().expect("a result begun");
    if total > r.total_rows {
        r.total_rows = total;
        r.truncated = true;
        return Ok(());
    }
    while rows.next()?.is_some() {
        if !out.count_row() {
            break;
        }
    }
    Ok(())
}

fn explain_script(
    c: &Connection,
    sql: &str,
    analyze: bool,
    max_rows: usize,
    out: &mut QueryOutcome,
) -> Result<()> {
    use plan::StmtKind;
    for stmt in split_statements(sql) {
        match (analyze, plan::classify(&stmt)) {
            (false, StmtKind::Other) => out
                .messages
                .push(format!("Sin plan (no se ejecutó): {}", plan::short(&stmt))),
            (false, _) => out.plans.push(plan_of(c, &stmt, false)?),
            (true, StmtKind::Read) => {
                run_script(c, &stmt, max_rows, out)?;
                out.plans.push(plan_of(c, &stmt, true)?);
            }
            (true, StmtKind::Other) => run_script(c, &stmt, max_rows, out)?,
            (true, StmtKind::Write) => {
                out.plans.push(plan_of(c, &stmt, false)?);
                run_script(c, &stmt, max_rows, out)?;
            }
        }
    }
    Ok(())
}

/// One statement's plan: the `explain_value` column of the EXPLAIN row.
fn plan_of(c: &Connection, stmt: &str, actual: bool) -> Result<dbine_driver::Plan> {
    let q = if actual {
        format!("EXPLAIN (ANALYZE, FORMAT JSON) {stmt}")
    } else {
        format!("EXPLAIN (FORMAT JSON) {stmt}")
    };
    let raw: String = c.query_row(&q, [], |r| r.get(1)).map_err(duck_error)?;
    // A `count` answered from table metadata has no operator tree, and
    // DuckDB 2.0 then returns `{"result":"error"}` instead of a profile.
    // The estimated plan still describes the statement.
    if actual && plan::unmeasured(&raw) {
        return plan_of(c, stmt, false);
    }
    plan::duck_json(stmt, &raw, actual).map_err(Error::Query)
}

fn type_name(stmt: &duckdb::Statement<'_>, i: usize) -> String {
    format!("{:?}", stmt.column_logical_type(i).id()).to_uppercase()
}

/// An interrupted statement reads as a cancellation, not an SQL error.
fn duck_error(e: duckdb::Error) -> Error {
    let msg = e.to_string();
    if msg.contains("INTERRUPT") || msg.contains("Interrupted") {
        Error::Cancelled
    } else {
        Error::Query(with_vss_hint(msg))
    }
}

/// A cell: scalars as JSON scalars, nested values as a compact JSON string.
fn cell(v: Value) -> serde_json::Value {
    match v {
        Value::List(_) | Value::Array(_) | Value::Struct(_) | Value::Map(_) => {
            nested(v).to_string().into()
        }
        Value::Union(inner) => cell(*inner),
        v => nested(v),
    }
}

fn nested(v: Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Null => J::Null,
        Value::Boolean(b) => b.into(),
        Value::TinyInt(i) => i.into(),
        Value::SmallInt(i) => i.into(),
        Value::Int(i) => i.into(),
        Value::BigInt(i) => json_i64(i),
        Value::HugeInt(i) => i64::try_from(i).map_or_else(|_| i.to_string().into(), json_i64),
        Value::UHugeInt(i) => u64::try_from(i).map_or_else(|_| i.to_string().into(), json_u64),
        Value::UTinyInt(i) => i.into(),
        Value::USmallInt(i) => i.into(),
        Value::UInt(i) => i.into(),
        Value::UBigInt(i) => json_u64(i),
        Value::Float(f) => json_f64(f as f64),
        Value::Double(f) => json_f64(f),
        Value::Decimal(d) => d.to_string().into(),
        // DuckDB's ±infinity, whatever the unit.
        Value::Timestamp(_, i64::MAX) => "infinity".into(),
        Value::Timestamp(_, t) if t == -i64::MAX => "-infinity".into(),
        Value::Timestamp(unit, t) => timestamp(unit.to_micros(t)).into(),
        Value::Text(s) | Value::Enum(s) => s.into(),
        Value::Blob(b) => json_bytes(&b),
        // WKB, whole: the map view reads it.
        Value::Geometry(b) => json_spatial_bytes(&b),
        Value::Date32(i32::MAX) => "infinity".into(),
        Value::Date32(d) if d == -i32::MAX => "-infinity".into(),
        Value::Date32(d) => chrono::DateTime::from_timestamp(d as i64 * 86_400, 0)
            .map_or_else(|| d.to_string(), |t| t.format("%Y-%m-%d").to_string())
            .into(),
        // TIME_NS keeps its nanoseconds (#260).
        Value::Time64(TimeUnit::Nanosecond, t) => clock(t, 9).into(),
        Value::Time64(unit, t) => time_of_day(unit.to_micros(t)).into(),
        Value::Interval {
            months,
            days,
            nanos,
        } => interval(months, days, nanos).into(),
        Value::List(items) | Value::Array(items) => {
            J::Array(items.into_iter().map(nested).collect())
        }
        Value::Struct(fields) => J::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), nested(v.clone())))
                .collect(),
        ),
        Value::Map(entries) => {
            // Keys may be any type; an object when they are all strings.
            if entries.keys().all(|k| matches!(k, Value::Text(_))) {
                J::Object(
                    entries
                        .iter()
                        .map(|(k, v)| {
                            (
                                if let Value::Text(s) = k {
                                    s.clone()
                                } else {
                                    String::new()
                                },
                                nested(v.clone()),
                            )
                        })
                        .collect(),
                )
            } else {
                J::Array(
                    entries
                        .iter()
                        .map(|(k, v)| J::Array(vec![nested(k.clone()), nested(v.clone())]))
                        .collect(),
                )
            }
        }
        Value::Union(inner) => nested(*inner),
        other => format!("{other:?}").into(),
    }
}

/// `2024-01-31 13:45:00[.ffffff]` (UTC for TIMESTAMPTZ).
fn timestamp(micros: i64) -> String {
    match chrono::DateTime::from_timestamp_micros(micros) {
        Some(t) if micros % 1_000_000 == 0 => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        Some(t) => t.format("%Y-%m-%d %H:%M:%S%.6f").to_string(),
        None => micros.to_string(),
    }
}

fn time_of_day(micros: i64) -> String {
    clock(micros, 6)
}

/// `13:45:00`, plus the fraction in `digits` digits when there is one, from
/// a count of `10^-digits` seconds (6 for `TIME`, 9 for `TIME_NS`).
fn clock(ticks: i64, digits: usize) -> String {
    let per = 10_i64.pow(digits as u32);
    let secs = ticks.div_euclid(per);
    let frac = ticks.rem_euclid(per);
    let s = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    if frac == 0 {
        s
    } else {
        format!("{s}.{frac:0digits$}")
    }
}

fn interval(months: i32, days: i32, nanos: i64) -> String {
    let mut parts = Vec::new();
    if months != 0 {
        parts.push(format!("{} years {} months", months / 12, months % 12));
    }
    if days != 0 {
        parts.push(format!("{days} days"));
    }
    if nanos != 0 || parts.is_empty() {
        let neg = if nanos < 0 { "-" } else { "" };
        parts.push(format!("{neg}{}", time_of_day((nanos / 1000).abs())));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_sql_is_quoted_and_escaped() {
        use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
        let r = hostile_request();
        let (st, pairs) =
            cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
        assert_eq!(
            st.render(|i| script_literal(&pairs[i].1)),
            r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
        );
        // A BLOB key by its bytes; text that looks like bytes stays text.
        assert_eq!(
            typed_literal("BLOB", &serde_json::json!("0x0A0B")),
            "from_hex('0A0B')"
        );
        assert_eq!(
            typed_literal("VARCHAR", &serde_json::json!("0x0A0B")),
            "'0x0A0B'"
        );
        assert_eq!(
            typed_literal("BLOB", &serde_json::json!("0x0A…")),
            "'0x0A…'"
        );
    }

    #[test]
    fn duckdb_syntax_is_the_parser_class() {
        assert!(is_syntax(&ScriptError::new("x").with_code("Parser")));
        assert!(!is_syntax(&ScriptError::new("x").with_code("Catalog")));
        // DDL is never prepared for the check.
        assert!(!CHECKED.contains(&"create") && !CHECKED.contains(&"alter"));
    }

    /// duckdb-rs' own `prepare` runs every statement but the last of a text
    /// DuckDB reads as several; the check's prepare leaves such a text alone
    /// and runs none of it (vendor/duckdb PATCHES.md).
    #[test]
    fn prepare_single_runs_no_statement_before_the_last() {
        let c = memory();
        c.execute_batch("CREATE TABLE t (x INTEGER)").unwrap();
        assert!(c
            .prepare_single("INSERT INTO t VALUES (1); SELECT 1")
            .unwrap()
            .is_none());
        assert!(c.prepare_single("SELECT 1 FROM t").unwrap().is_some());
        assert!(c.prepare_single("SELECT (1 FROM t").is_err());
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    fn run(c: &Connection, sql: &str, max: usize) -> (QueryOutcome, Result<()>) {
        let mut out = QueryOutcome::default();
        let r = run_script(c, sql, max, &mut out);
        (out, r)
    }

    pub(crate) fn memory() -> Connection {
        loader::ensure_blocking();
        Connection::open_in_memory().unwrap()
    }

    #[test]
    fn statistics_refresh_only_for_databases() {
        let all = drivers();
        let db = all.iter().find(|d| d.info().id == "duckdb").unwrap();
        assert!(db.supports_refresh_statistics());
        let s = db
            .refresh_statistics_script(&["memory.ventas.clientes".into()])
            .unwrap();
        assert_eq!(s.statements, [r#"ANALYZE "memory"."ventas"."clientes";"#]);
        let files = all.iter().find(|d| d.info().id == "duckdb_files").unwrap();
        assert!(!files.supports_refresh_statistics());
        assert!(files.refresh_statistics_script(&["a.b".into()]).is_err());
    }

    #[test]
    fn script_yields_one_result_per_statement() {
        let c = memory();
        let (out, r) = run(
            &c,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, b BLOB, d DATE, ts TIMESTAMP, l INTEGER[], s STRUCT(a INT), x DECIMAL(10,2));
             INSERT INTO t VALUES (1, '\\xCA\\xFE'::BLOB, DATE '2024-01-31', TIMESTAMP '2024-01-31 13:45:00', [1,2], {'a': 1}, 1.50), (2, NULL, NULL, NULL, NULL, NULL, NULL);
             UPDATE t SET x = 2 WHERE id = 2;
             SELECT * FROM t ORDER BY id;",
            1,
        );
        r.unwrap();
        let res = &out.results;
        assert_eq!(res.len(), 4, "{res:?}");
        assert_eq!(res[0].rows_affected, Some(0));
        assert_eq!(res[1].rows_affected, Some(2));
        assert_eq!(res[2].rows_affected, Some(1));
        assert_eq!(res[3].columns.len(), 7);
        assert_eq!(
            res[3].rows[0],
            vec![
                serde_json::json!(1),
                "0xCAFE".into(),
                "2024-01-31".into(),
                "2024-01-31 13:45:00".into(),
                "[1,2]".into(),
                "{\"a\":1}".into(),
                "1.50".into()
            ]
        );
        assert_eq!(res[3].total_rows, 2);
        assert!(res[3].truncated);
    }

    #[test]
    fn returning_and_show_are_result_sets() {
        let c = memory();
        let (out, r) = run(
            &c,
            "CREATE TABLE t (a INT); INSERT INTO t VALUES (7) RETURNING a; SHOW TABLES;",
            10,
        );
        r.unwrap();
        assert_eq!(out.results[1].rows, vec![vec![serde_json::json!(7)]]);
        assert_eq!(out.results[2].rows, vec![vec![serde_json::json!("t")]]);
    }

    #[test]
    fn a_failing_statement_keeps_earlier_results() {
        let c = memory();
        let (out, r) = run(&c, "SELECT 1; SELECT * FROM missing; SELECT 2;", 10);
        assert!(r.is_err_and(|e| e.is_query()));
        assert_eq!(out.results.len(), 1);
    }

    #[test]
    fn errors_carry_class_line_and_caret() {
        let c = memory();
        let script = "SELECT 1;\nSELECT *\n  FROM missing;";
        let e = run(&c, script, 10).1.unwrap_err().to_script_error();
        assert_eq!(e.code.as_deref(), Some("Catalog"), "{e:?}");
        assert_eq!(e.line, Some(3));
        assert_eq!(e.offset, Some(script.find("missing").unwrap()), "{e:?}");
        let e = run(&c, "selec 1", 10).1.unwrap_err().to_script_error();
        assert_eq!(
            (e.code.as_deref(), e.line, e.offset),
            (Some("Parser"), Some(1), Some(0))
        );
    }

    #[test]
    fn dollar_quotes_and_escapes_stay_in_their_statement() {
        let c = memory();
        let (out, r) = run(
            &c,
            "SELECT $$a;b$$ AS x; SELECT $t$c;'d$t$; SELECT E'it\\'s;' AS y",
            10,
        );
        r.unwrap();
        assert_eq!(out.results.len(), 3, "{:?}", out.results);
        assert_eq!(out.results[0].rows[0][0], serde_json::json!("a;b"));
        assert_eq!(out.results[2].rows[0][0], serde_json::json!("it's;"));
    }

    #[test]
    fn transactions_are_followed() {
        let c = memory();
        let mut tx = Tx {
            manual: true,
            ..Default::default()
        };
        let mut out = QueryOutcome::default();
        let mut go = |sql: &str, tx: &mut Tx| run_script_tx(&c, sql, 10, tx, &mut out);
        go("SELECT 1", &mut tx).unwrap();
        assert_eq!(tx.state, TxState::Idle, "a read opens nothing");
        go("CREATE TABLE t (a INT PRIMARY KEY)", &mut tx).unwrap();
        assert_eq!(tx.state, TxState::Open);
        go("ROLLBACK", &mut tx).unwrap();
        assert_eq!(tx.state, TxState::Idle);
        assert!(go("SELECT * FROM t", &mut tx).is_err(), "rolled back");
        go("CREATE TABLE t (a INT PRIMARY KEY)", &mut tx).unwrap();
        assert!(go("selec 1", &mut tx).is_err());
        assert_eq!(tx.state, TxState::Open, "a parser error doesn't abort");
        go("INSERT INTO t VALUES (1)", &mut tx).unwrap();
        assert!(go("SELECT * FROM nope", &mut tx).is_err());
        assert_eq!(tx.state, TxState::Failed, "a catalog error aborts");
        go("ROLLBACK", &mut tx).unwrap();
        let mut auto = Tx::default();
        go("BEGIN", &mut auto).unwrap();
        assert_eq!(auto.state, TxState::Open);
        go("COMMIT", &mut auto).unwrap();
        assert_eq!(auto.state, TxState::Idle);
    }

    #[test]
    fn temporal_formatting() {
        assert_eq!(time_of_day(3_723_000_001), "01:02:03.000001");
        assert_eq!(time_of_day(3_723_000_000), "01:02:03");
        assert_eq!(clock(45_296_123_456_789, 9), "12:34:56.123456789");
        assert_eq!(clock(3_723_000_000_001, 9), "01:02:03.000000001");
        assert_eq!(clock(3_723_500_000_000, 9), "01:02:03.500000000");
        assert_eq!(clock(3_723_000_000_000, 9), "01:02:03");
        assert_eq!(interval(14, 3, 0), "1 years 2 months 3 days");
        assert_eq!(timestamp(0), "1970-01-01 00:00:00");
    }

    /// #260: a `TIME_NS` (what a Parquet `TIME` in nanoseconds reads as)
    /// shows its nine digits, alone, `NULL` and nested, in a query's result
    /// and in a transfer read; it used to panic the driver.
    #[test]
    fn time_ns_keeps_its_nanoseconds() {
        use dbine_driver::transfer::{BatchSink, Cell, ReadSpec, RowBatch, TransferColumn};
        let c = memory();
        let (out, r) = run(
            &c,
            "SELECT TIME_NS '12:34:56.123456789' AS t, NULL::TIME_NS AS n, \
             [TIME_NS '01:02:03.000000001'] AS l, {'a': TIME_NS '23:59:59.999999999'} AS s, \
             TIME '13:45:00.123456' AS us",
            10,
        );
        r.unwrap();
        assert_eq!(
            out.results[0].rows[0],
            vec![
                serde_json::json!("12:34:56.123456789"),
                serde_json::Value::Null,
                "[\"01:02:03.000000001\"]".into(),
                "{\"a\":\"23:59:59.999999999\"}".into(),
                "13:45:00.123456".into(),
            ]
        );

        #[derive(Default)]
        struct Collect(Vec<Vec<Cell>>);
        impl BatchSink for Collect {
            fn begin(&mut self, _: &[TransferColumn]) -> std::io::Result<()> {
                Ok(())
            }
            fn batch(&mut self, b: RowBatch) -> std::io::Result<()> {
                self.0.extend(b.rows);
                Ok(())
            }
        }
        c.execute_batch(
            "CREATE TABLE tns (t TIME_NS, l TIME_NS[], s STRUCT(a TIME_NS));
             INSERT INTO tns VALUES (TIME_NS '12:34:56.123456789', [TIME_NS '01:02:03.000000001'], \
             {'a': TIME_NS '23:59:59.999999999'}), (NULL, NULL, NULL);",
        )
        .unwrap();
        let sink = Arc::new(Mutex::new(Collect::default()));
        let spec = ReadSpec {
            table: ObjectRef {
                kind: kinds::TABLE.into(),
                schema: Some("main".into()),
                name: "tns".into(),
            },
            columns: None,
            filter: None,
        };
        let sink_ref: dbine_driver::transfer::BatchSinkRef = sink.clone();
        assert_eq!(transfer::read(&c, "memory", &spec, &sink_ref).unwrap(), 2);
        let rows = std::mem::take(&mut sink.lock().unwrap().0);
        assert_eq!(
            rows,
            vec![
                vec![
                    Cell::Time("12:34:56.123456789".into()),
                    Cell::Json("[\"01:02:03.000000001\"]".into()),
                    Cell::Json("{\"a\":\"23:59:59.999999999\"}".into()),
                ],
                vec![Cell::Null, Cell::Null, Cell::Null],
            ]
        );
    }

    /// A value of every type DuckDB lists, alone, in a list and in a struct,
    /// reads without a panic (#260 was `TIME_NS`'s).
    #[test]
    fn every_type_reads_without_panicking() {
        let c = memory();
        let names: Vec<String> = c
            .prepare("SELECT DISTINCT type_name FROM duckdb_types() ORDER BY 1")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        // The first of these that casts to a type, not NULL, is its sample.
        const SAMPLES: &[&str] = &[
            "1",
            "'12:34:56.123456789'",
            "'2024-01-02 03:04:05.123456789'",
            "'12:34:56+02'",
            "'1 day 2 hours'",
            "'123e4567-e89b-12d3-a456-426614174000'",
            "'101'",
            "'POINT (1 2)'",
            "'{\"a\": 1}'",
            "'\\x01\\x02'::BLOB",
            "'x'",
            "true",
        ];
        let mut exprs: Vec<String> = [
            "[1.5, 2.5]::FLOAT[2]",
            "{'a': 1, 'b': 'x'}",
            "MAP {'k': 1}",
            "MAP {1: 'x'}",
            "union_value(n := 1)::UNION(n INTEGER, s VARCHAR)",
            "'b'::ENUM('a', 'b')",
            "1.5::DECIMAL(4,1)",
            "1.5::DECIMAL(9,2)",
            "1.5::DECIMAL(18,3)",
            "1.5::DECIMAL(38,10)",
            "12::DECIMAL(38,0)",
            "340282366920938463463374607431768211455::UHUGEINT",
            "123456789012345678901234567890::BIGNUM",
        ]
        .map(String::from)
        .to_vec();
        let mut skipped = Vec::new();
        for ty in &names {
            let sample = SAMPLES
                .iter()
                .map(|s| format!("CAST({s} AS {ty})"))
                .find(|e| {
                    c.query_row(&format!("SELECT ({e}) IS NOT NULL"), [], |r| {
                        r.get::<_, bool>(0)
                    })
                    .unwrap_or(false)
                });
            match sample {
                Some(e) => exprs.push(e),
                None => skipped.push(ty.as_str()),
            }
        }
        for ty in [
            "time_ns",
            "timetz",
            "timestamp_ns",
            "interval",
            "bit",
            "geometry",
        ] {
            assert!(
                exprs.iter().any(|e| e.ends_with(&format!(" AS {ty})"))),
                "no sample of {ty}"
            );
        }
        let mut panicked = Vec::new();
        let mut failed = Vec::new();
        for e in &exprs {
            for sql in [
                format!("SELECT {e}"),
                format!("SELECT [{e}]"),
                format!("SELECT {{'a': {e}}}"),
            ] {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&c, &sql, 1)));
                match r {
                    Err(p) => panicked.push(format!(
                        "{sql}: {}",
                        p.downcast_ref::<String>()
                            .cloned()
                            .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                            .unwrap_or_default()
                    )),
                    Ok((_, Err(err))) => failed.push(format!("{sql}: {err}")),
                    Ok(_) => {}
                }
            }
        }
        eprintln!("no sample: {skipped:?}\nerrors: {failed:#?}");
        assert!(panicked.is_empty(), "{panicked:#?}");
    }

    #[tokio::test]
    async fn isolated_sessions_share_nothing() {
        loader::ensure().await.unwrap();
        let [duck, _] = <[_; 2]>::try_from(drivers()).ok().unwrap();
        let shared = ConnectionConfig {
            driver: "duckdb".into(),
            host: ":memory:".into(),
            ..Default::default()
        };
        let mut isolated = shared.clone();
        isolated.options.insert("isolated".into(), "true".into());
        let mut a = duck.connect(&isolated, None).await.unwrap();
        let mut b = duck.connect(&isolated, None).await.unwrap();
        let mut plain = duck.connect(&shared, None).await.unwrap();
        let mut out = QueryOutcome::default();
        a.execute("CREATE TABLE nbx_only_a AS SELECT 1 AS x", 10, &mut out)
            .await
            .unwrap();
        for s in [&mut b, &mut plain] {
            let mut out = QueryOutcome::default();
            let r = s.execute("SELECT * FROM nbx_only_a", 10, &mut out).await;
            assert!(
                r.is_err() || out.error.is_some(),
                "another session sees the isolated table"
            );
        }
        // Nothing on disk: no file named after the host.
        assert!(!std::path::Path::new(":memory:").exists());
    }

    #[test]
    fn the_extension_repository_is_checked_and_escaped() {
        let with = |v: &str| {
            let mut cfg = ConnectionConfig::default();
            cfg.options.insert(EXTENSION_REPOSITORY.into(), v.into());
            extension_repository_sql(&cfg)
        };
        assert_eq!(with("").unwrap(), None);
        assert_eq!(with("   ").unwrap(), None);
        assert_eq!(
            with(" https://ext.example.com/duckdb ").unwrap().unwrap(),
            "SET custom_extension_repository = 'https://ext.example.com/duckdb'; \
             SET autoinstall_extension_repository = 'https://ext.example.com/duckdb';"
        );
        // A quote stays inside the literal.
        let sql = with("/srv/it's ext").unwrap().unwrap();
        assert!(
            sql.starts_with("SET custom_extension_repository = '/srv/it''s ext';"),
            "{sql}"
        );
        for ok in [
            "http://10.0.0.5:8080",
            "/opt/ext",
            "C:\\ext",
            "D:/ext",
            "\\\\srv\\ext",
        ] {
            assert!(with(ok).is_ok_and(|s| s.is_some()), "{ok}");
        }
        for bad in [
            "ext/relative",
            "~/ext",
            "ftp://host/ext",
            "s3://bucket/ext",
            "https://",
            "https:///path",
            "http://host/a b",
            "/ext\n; INSTALL x",
        ] {
            assert!(
                matches!(with(bad), Err(Error::Connect(m)) if m == BAD_REPOSITORY),
                "{bad}"
            );
        }
    }

    /// Every session of a connection with a repository has it set before
    /// anything runs, and `INSTALL` reads from there (an empty local folder:
    /// the error names its path).
    #[tokio::test]
    async fn sessions_install_from_the_connection_repository() {
        loader::ensure().await.unwrap();
        let [duck, files] = <[_; 2]>::try_from(drivers()).ok().unwrap();
        let repo = std::env::temp_dir().join(format!("dbine-ext-repo-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let path = repo.to_string_lossy().to_string();
        let mut cfg = ConnectionConfig {
            driver: "duckdb".into(),
            host: ":memory:".into(),
            ..Default::default()
        };
        cfg.options.insert("isolated".into(), "true".into());
        cfg.options
            .insert(EXTENSION_REPOSITORY.into(), path.clone());
        let mut s = duck.connect(&cfg, None).await.unwrap();
        for setting in [
            "custom_extension_repository",
            "autoinstall_extension_repository",
        ] {
            let mut out = QueryOutcome::default();
            s.execute(
                &format!("SELECT current_setting('{setting}')"),
                10,
                &mut out,
            )
            .await
            .unwrap();
            assert_eq!(
                out.results[0].rows[0][0],
                serde_json::json!(path),
                "{setting}"
            );
        }
        let mut out = QueryOutcome::default();
        let r = s.execute("INSTALL tpcds", 10, &mut out).await;
        let e = r
            .err()
            .map(|e| e.to_string())
            .or(out.error)
            .expect("an empty repository");
        assert!(e.contains(&path), "{e}");
        drop(s);

        // The files preset too.
        let mut fcfg = ConnectionConfig {
            driver: "duckdb_files".into(),
            host: path.clone(),
            ..Default::default()
        };
        fcfg.options
            .insert(EXTENSION_REPOSITORY.into(), path.clone());
        let mut s = files.connect(&fcfg, None).await.unwrap();
        let mut out = QueryOutcome::default();
        s.execute(
            "SELECT current_setting('custom_extension_repository')",
            10,
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(out.results[0].rows[0][0], serde_json::json!(path));
        drop(s);

        // A value that isn't an address or a full path doesn't connect.
        cfg.options
            .insert(EXTENSION_REPOSITORY.into(), "ext/relative".into());
        assert!(duck.connect(&cfg, None).await.is_err());
        std::fs::remove_dir_all(&repo).unwrap();
    }

    #[tokio::test]
    async fn without_download_it_connects_once_duckdb_is_there() {
        loader::ensure().await.unwrap();
        let [duck, _] = <[_; 2]>::try_from(drivers()).ok().unwrap();
        let mut cfg = ConnectionConfig {
            driver: "duckdb".into(),
            host: ":memory:".into(),
            ..Default::default()
        };
        cfg.options.insert("isolated".into(), "true".into());
        cfg.options.insert(NO_DOWNLOAD.into(), "true".into());
        assert!(library_installed());
        let mut s = duck.connect(&cfg, None).await.unwrap();
        let catalog = s.function_catalog().await.unwrap();
        assert!(catalog.iter().any(|f| f.name == "upper"), "the built-ins");
    }

    #[tokio::test]
    async fn a_single_file_is_its_own_database() {
        loader::ensure().await.unwrap();
        let dir = std::env::temp_dir().join(format!("dbine-single-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Quotes in the name and the path: the view and read_csv_auto() quote them.
        let file = dir.join("it's \"ventas\".csv");
        std::fs::write(&file, "id,total\n1,10\n2,20\n").unwrap();
        std::fs::write(dir.join("otro.csv"), "x\n1\n").unwrap();
        let [_, files] = <[_; 2]>::try_from(drivers()).ok().unwrap();
        let mut cfg = ConnectionConfig {
            driver: "duckdb_files".into(),
            host: file.to_string_lossy().into(),
            ..Default::default()
        };
        cfg.options.insert(files::SINGLE.into(), "true".into());
        let mut s = files.connect(&cfg, None).await.unwrap();
        let views: Vec<String> = s
            .list_objects()
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.name)
            .collect();
        assert_eq!(views, ["it's \"ventas\""], "only the file, not its folder");
        let mut out = QueryOutcome::default();
        s.execute(
            r#"SELECT sum(total) AS t FROM "it's ""ventas""""#,
            10,
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(out.error, None);
        assert_eq!(out.results[0].rows, [[serde_json::json!(30)]]);
        // A file DuckDB can't read is the connection's error.
        let bad = dir.join("roto.parquet");
        std::fs::write(&bad, "no").unwrap();
        cfg.host = bad.to_string_lossy().into();
        assert!(files.connect(&cfg, None).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_scripts() {
        let [db, files] = <[_; 2]>::try_from(drivers()).ok().unwrap();
        let spec = db.schema_spec().unwrap();
        assert!(!spec.owner && spec.cascade && spec.privileges.is_empty());
        assert_eq!(
            db.create_schema_script(None, "ven\"tas", None).unwrap(),
            r#"CREATE SCHEMA "ven""tas""#
        );
        assert!(matches!(
            db.create_schema_script(None, "v", Some("ana")),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(
            db.drop_schema_script(None, "v", false).unwrap(),
            r#"DROP SCHEMA "v""#
        );
        assert_eq!(
            db.drop_schema_script(None, "v", true).unwrap(),
            r#"DROP SCHEMA "v" CASCADE"#
        );
        // The menu's catalog qualifies the schema.
        assert_eq!(
            db.create_schema_script(Some("mi base"), "v", None).unwrap(),
            r#"CREATE SCHEMA "mi base"."v""#
        );
        assert_eq!(
            db.drop_schema_script(Some("b\"x"), "v", true).unwrap(),
            r#"DROP SCHEMA "b""x"."v" CASCADE"#
        );
        assert!(files.schema_spec().is_none());
        assert!(matches!(
            files.create_schema_script(None, "v", None),
            Err(Error::Unsupported(_))
        ));
    }

    /// A TIMESTAMPTZ cell gets `+00` only when it's a timestamp: any other
    /// text (a file's cell, another database's) stays one quoted literal,
    /// so a typed INSERT script is one statement per batch whatever the
    /// cells say.
    #[test]
    fn a_timestamptz_cell_is_one_literal_whatever_it_says() {
        let d = drivers().remove(0);
        let cols = [dbine_driver::ResultColumn::new(
            "ts".to_string(),
            "TIMESTAMPTZ".to_string(),
        )];
        let target = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: Some("main".into()),
            name: "t".into(),
        };
        for cell in [
            "2024-01-01 10:00:00'); SELECT ('",
            "2024-01-01 10:00:00' || 'x",
            "2024-01-01 1'",
            "x 1'",
        ] {
            let script = d
                .insert_script_typed(&target, &cols, &[vec![serde_json::json!(cell)]])
                .unwrap();
            assert_eq!(split_statements(&script).len(), 1, "{script}");
            assert!(script.contains(&cell.replace('\'', "''")), "{script}");
        }
        // Timestamps still say they're UTC.
        for (cell, lit) in [
            ("2024-01-31 13:45:00", "'2024-01-31 13:45:00+00'"),
            (
                "2024-01-31 13:45:00.123456",
                "'2024-01-31 13:45:00.123456+00'",
            ),
            ("2024-01-31T13:45:00", "'2024-01-31T13:45:00+00'"),
        ] {
            assert_eq!(
                utc_literal("TIMESTAMPTZ", &serde_json::json!(cell)).as_deref(),
                Some(lit)
            );
        }
        for not in [
            "infinity",
            "2024-01-31 13:45:00+02",
            "2024-01-31  13:45:00",
            "2024-01-31 13:45:00.",
            "2024-01-31 13:45:00 x",
            "2024-01-31 13:45",
        ] {
            assert_eq!(
                utc_literal("TIMESTAMPTZ", &serde_json::json!(not)),
                None,
                "{not}"
            );
        }
    }
}
