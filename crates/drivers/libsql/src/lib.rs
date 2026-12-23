//! libSQL / Turso over HTTP (Hrana, `POST /v2/pipeline`), with no native
//! client: libSQL is SQLite's SQL, so the designer, the DDL, the catalog
//! reader, the plans and the monitor are the SQLite driver's, run over the
//! network. A local libSQL database is a SQLite file: the SQLite driver
//! opens it.

mod hrana;
mod search;
#[path = "../../influxdb/src/tls_http.rs"]
mod tls_http;
mod transfer;

use dbine_driver::sql::{
    leading_keyword, quote_ident, select_top, Limit, Quote, ScriptDefaults, ScriptDialect,
    ScriptMode,
};
use dbine_driver::{
    async_trait, kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject,
    DdlParts, DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind, Language,
    MonitorSnapshot, ObjectKindInfo, ObjectPage, ObjectQuery, ObjectRef, QueryOutcome, Result,
    ResultColumn, ScriptError, Session, TableSchema, TxState,
};
use dbine_driver_sqlite::properties::{self, Flavor};
use dbine_driver_sqlite::schema::Rows;
use dbine_driver_sqlite::syntax::{is_syntax, CHECKED};
use dbine_driver_sqlite::{
    functions as sqlite_functions, index_usage, monitor as sqlite_monitor, objects_page, plan,
    schema, stats, vector,
};
use hrana::{Client, StmtResult};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(LibsqlDriver { info: info() })]
}

fn info() -> DriverInfo {
    DriverInfo {
        // The URL says it: libsql://, wss:// and https:// (and a bare host)
        // verify the certificate; ws:// and http:// are plaintext.
        tls: dbine_driver::TlsSupport::InUrl,
        tls_port: None,
        id: "libsql",
        name: "libSQL / Turso",
        family: Family::Relational,
        language: Language::Sql,
        dialect: "sqlite",
        default_port: 8080,
        fields: vec![
            Field::new("host", "URL de la base", FieldKind::Text)
                .required()
                .placeholder("libsql://mibase-miorg.turso.io o http://localhost:8080")
                .help("Turso: turso db show <base> --url. Para un archivo local usá la conexión SQLite."),
            Field::new("auth_token", "Token", FieldKind::Password)
                .secret()
                .help("Turso: turso db tokens create <base>. Vacío si el servidor no pide autenticación."),
            Field::read_only(),
        ],
        databases_label: "",
        has_schemas: false,
        object_kinds: vec![ObjectKindInfo::tables(), schema::virtual_tables(), ObjectKindInfo::views(), ObjectKindInfo::triggers()],
    }
}

struct LibsqlDriver {
    info: DriverInfo,
}

/// The type of the column an index's key starts with, as `t` has it.
fn key_type(t: &TableSchema, ix: &dbine_driver::IndexDef) -> Option<String> {
    ix.columns
        .first()
        .and_then(|k| t.columns.iter().find(|c| &c.name == k))
        .map(|c| c.data_type.to_ascii_lowercase())
}

/// `new` with only the indexes a sync makes or changes: one the table
/// already has, on a column of the same type, stays as the server has it.
fn changed_indexes(old: &TableSchema, new: &TableSchema) -> TableSchema {
    let mut t = new.clone();
    t.indexes.retain(|n| {
        !old.indexes.iter().any(|o| {
            o.name.eq_ignore_ascii_case(&n.name)
                && o.columns == n.columns
                && dbine_driver::vector::same_index(&o.vector, &n.vector)
                && key_type(old, o) == key_type(new, n)
        })
    });
    t
}

/// SQLite's, minus `PRAGMA legacy_alter_table`: the libSQL server refuses it
/// ("unsupported statement"). The foreign-keys PRAGMAs around a rebuild stay.
fn sync_script(changes: &[dbine_driver::TableChange]) -> Result<dbine_driver::SyncScript> {
    let mut script = schema::sync_script(changes)?;
    for st in &mut script.statements {
        if st.contains("legacy_alter_table") {
            *st = st
                .lines()
                .filter(|l| !l.contains("legacy_alter_table"))
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    Ok(script)
}

#[async_trait]
impl Driver for LibsqlDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn supports_explain(&self) -> bool {
        true
    }

    /// SQLite's (see the SQLite driver): `[name]` too, trigger bodies whole.
    fn script_dialect(&self) -> ScriptDialect {
        ScriptDialect {
            bracket_idents: true,
            ..ScriptDialect::generic()
        }
    }

    /// One statement per request on the session's Hrana stream, which keeps
    /// its state (temp tables, PRAGMAs, an open transaction).
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::PerStatement
    }

    /// As sqlite3 (and `turso db shell`): go on after an error.
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults {
            continue_on_error: true,
            confirm_unsafe_dml: true,
        }
    }

    /// On Hrana 3 servers (Turso, current sqld); older ones say so when
    /// Manual is chosen.
    fn supports_manual_transactions(&self) -> bool {
        true
    }

    /// Databases are created and dropped through Turso's platform API (or
    /// sqld's admin API), not with SQL.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            create_database: false,
            drop_database: false,
            foreign_keys: true,
            enforced_foreign_keys: true,
            monitor: true,
            database_properties: true,
            server_settings: true,
            vectors: true,
            ..Default::default()
        }
    }

    /// `user_version` and the connection's PRAGMAs; the server keeps the
    /// rest (see `dbine_driver_sqlite::settings`).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        dbine_driver_sqlite::settings::script(Flavor::Libsql, changes)
            .map(dbine_driver::settings::terminated)
    }

    /// Only `user_version`: sqld refuses the other PRAGMAs that write and
    /// `VACUUM` (see `dbine_driver_sqlite::properties`).
    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::script(Flavor::Libsql, database, changes)
    }

    /// SQLite's, with libSQL's vector types and vector index.
    fn designer(&self) -> Option<DesignerSpec> {
        Some(schema::libsql_designer())
    }

    /// The contract's scripts, with a vector made in its column's format
    /// (`vector32('[…]')`, `vector64('[…]')`…), which the statement reads
    /// from the catalog.
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        Ok(vector::scripts::insert(
            vector::Engine::Libsql,
            target,
            columns,
            rows,
        ))
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        Ok(vector::scripts::update(
            vector::Engine::Libsql,
            target,
            changes,
        ))
    }

    fn delete_script(&self, target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
        Ok(vector::scripts::delete(target, keys))
    }

    /// With the target's types, a vector goes straight in its column's
    /// format (`F64_BLOB` gets vector64('[…]')); a column whose type
    /// isn't libSQL's still reads it from the catalog. Deletes keep the
    /// contract's default: vectors are never in a key.
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        Ok(vector::scripts::insert_typed(
            vector::Engine::Libsql,
            target,
            columns,
            rows,
        ))
    }

    /// Bytes the user gave as such (a file loaded into a cell) are a blob
    /// whatever the column says, an empty file too; the rest as
    /// [`Self::insert_script_typed`].
    fn insert_script_binary(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<Value>],
        binary: &[Vec<String>],
    ) -> Result<String> {
        Ok(vector::scripts::insert_binary(
            vector::Engine::Libsql,
            target,
            columns,
            rows,
            binary,
        ))
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        Ok(vector::scripts::update_typed(
            vector::Engine::Libsql,
            target,
            changes,
            types,
        ))
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        schema::create_templates()
    }

    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(search::spec())
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        search::search(target, req, &|q| self.filtered_browse(q, &req.filters))
    }

    /// A vector index libSQL can't make on its column (one without a
    /// dimension, L2 on a 1-bit one) is refused here, with why. One a
    /// server already holds as it is (read for a clone, a script export or
    /// a migration from libSQL) is written as it is: an L2 one on 1-bit
    /// vectors, which sqld takes, with a warning above it.
    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        if parts.indexes {
            schema::check_vector_columns(table, schema::held_vector_index).map_err(Error::Query)?;
        }
        Ok(schema::table_ddl(table, parts))
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    /// SQLite's catalog read (indexes, keys, `dbstat` sizes where the
    /// server has it); no usage counters (see `dbine_driver_sqlite::index_usage`).
    fn supports_index_usage(&self) -> bool {
        true
    }

    /// A BLOB the grid cut at 1 KiB, read whole by its row's key.
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into a BLOB column as `X'…'`, as on SQLite.
    fn writes_binary_hex(&self) -> bool {
        true
    }

    /// Prepared multi-row INSERTs over Hrana, a transaction per commit
    /// window (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Notebook writes: a `TEMP` staging table loaded with prepared inserts, then `UPDATE … FROM`
    /// / `INSERT … SELECT` in one transaction (Hrana 3: the stream keeps it).
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
    }

    /// SQLite's: columns are added in place; any other change rebuilds the table.
    /// The vector indexes it makes or changes are checked as the DDL's; one
    /// a server holds (a compare's source) passes as long as its column
    /// keeps its type: an L2 index left on a column turned into 1-bit
    /// vectors is a new one, refused.
    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        use dbine_driver::TableChange;
        for ch in changes {
            match ch {
                TableChange::Create { table } => {
                    schema::check_vector_columns(table, schema::held_vector_index)
                }
                TableChange::Alter { old, new } => {
                    schema::check_vector_columns(&changed_indexes(old, new), |ix| {
                        schema::held_vector_index(ix)
                            && key_type(old, ix).is_none_or(|o| Some(o) == key_type(new, ix))
                    })
                }
                _ => Ok(()),
            }
            .map_err(Error::Query)?;
        }
        sync_script(changes)
    }

    /// SQLite's, without `PRAGMA legacy_alter_table` (the server refuses it;
    /// it is off there).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        Some(dbine_driver_sqlite::rename::spec(Flavor::Libsql))
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        dbine_driver_sqlite::rename::script(Flavor::Libsql, req)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let token = cfg
            .option("auth_token")
            .or(cfg.password.as_deref().filter(|p| !p.is_empty()))
            .map(str::to_string);
        let mut client = Client::new(cfg, token)?;
        // Re-applied whenever the server starts a new stream.
        client.init.push("PRAGMA foreign_keys = ON".into());
        if cfg.read_only {
            // Not every server honours it (sqld doesn't): statements are
            // checked here too.
            client.init.push("PRAGMA query_only = ON".into());
        }
        client.execute("SELECT 1").await.map_err(|e| match e {
            Error::Query(m) => Error::Connect(m),
            other => other,
        })?;
        client.detect_v3().await;
        Ok(Box::new(LibsqlSession {
            client,
            read_only: cfg.read_only,
            manual: false,
        }))
    }
}

struct LibsqlSession {
    client: Client,
    read_only: bool,
    /// Manual transactions: a statement that writes opens one when none is open.
    manual: bool,
}

/// Whether, in manual mode, `stmt` opens a transaction: anything but reads,
/// transaction control and what SQLite refuses inside one (VACUUM).
fn opens_transaction(stmt: &str) -> bool {
    const NO: &[&str] = &[
        "select",
        "with",
        "values",
        "explain",
        "pragma",
        "begin",
        "commit",
        "end",
        "rollback",
        "savepoint",
        "release",
        "vacuum",
        "attach",
        "detach",
    ];
    leading_keyword(stmt, &ScriptDialect::generic()).is_some_and(|k| !NO.contains(&k.as_str()))
}

/// A failed statement: Hrana's code, and the line when sqld's parser says
/// where ("syntax error around L2:7").
fn step_error(e: hrana::StepError, single: bool) -> Error {
    let mut se = ScriptError::new(e.message.clone());
    if let Some(c) = e.code {
        se = se.with_code(c);
    }
    if single {
        if let Some(line) = e
            .message
            .split("around L")
            .nth(1)
            .and_then(|r| r.split(':').next())
            .and_then(|l| l.parse::<u32>().ok())
        {
            se = se.at_line(line.max(1));
        }
    }
    se.into()
}

/// Statements of a script, split where SQLite would (`sqlite3_complete`:
/// a trigger's `BEGIN … END` stays whole, `;` in strings and comments
/// doesn't split).
fn split_script(sql: &str) -> Vec<String> {
    fn complete(s: &str) -> bool {
        match std::ffi::CString::new(s) {
            // SAFETY: a NUL-terminated string that outlives the call.
            Ok(c) => unsafe { rusqlite::ffi::sqlite3_complete(c.as_ptr()) != 0 },
            Err(_) => false,
        }
    }
    fn has_code(s: &str) -> bool {
        let mut rest = s;
        loop {
            rest = rest.trim_start();
            if let Some(r) = rest.strip_prefix("--") {
                rest = r.split_once('\n').map_or("", |x| x.1);
            } else if let Some(r) = rest.strip_prefix("/*") {
                rest = r.split_once("*/").map_or("", |x| x.1);
            } else {
                return !rest
                    .trim_matches(|c: char| c == ';' || c.is_whitespace())
                    .is_empty();
            }
        }
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (i, ch) in sql.char_indices() {
        if ch == ';' && complete(&sql[start..=i]) {
            let piece = sql[start..i].trim();
            if has_code(piece) {
                out.push(piece.to_string());
            }
            start = i + 1;
        }
    }
    let rest = sql[start..].trim();
    if has_code(rest) {
        out.push(rest.to_string());
    }
    out
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn int(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}

fn push_result(r: StmtResult, max_rows: usize, out: &mut QueryOutcome) {
    if r.cols.is_empty() {
        out.push_affected(r.affected);
        return;
    }
    out.begin_result(
        r.cols
            .into_iter()
            .map(|(name, type_name)| {
                // libSQL's vector types (`F32_BLOB(3)`…); the rows are
                // decoded already (`hrana::vector_cell`).
                let meta = dbine_driver_sqlite::vector::meta(&type_name);
                let col = ResultColumn::new(name, type_name);
                match meta {
                    Some(m) => col.with_vector(m),
                    None => col,
                }
            })
            .collect(),
    );
    for row in r.rows {
        out.push_row(row, max_rows);
    }
    // Rows past the cap arrived too (one response holds them all): only
    // counted, so the total stays exact.
    for _ in 0..r.skipped {
        if !out.count_row() {
            break;
        }
    }
}

/// The rows of each result worth converting: those the grid keeps, or
/// every one for a row sink (an export).
fn kept(max_rows: usize, out: &QueryOutcome) -> usize {
    if out.sink.is_some() {
        usize::MAX
    } else {
        max_rows
    }
}

impl LibsqlSession {
    fn notices(&mut self, out: &mut QueryOutcome) {
        for n in std::mem::take(&mut self.client.notices) {
            out.warning(n);
        }
    }

    /// Run `f` (a sync function that asks for query results) against the
    /// server: each round runs the queries it asked for and weren't known
    /// yet in one pipeline, until it asks for nothing new. This is how the
    /// SQLite driver's catalog reader and monitor run over HTTP.
    async fn replay<T>(
        &mut self,
        f: impl Fn(&mut dyn FnMut(&str) -> std::result::Result<Rows, String>) -> T,
    ) -> Result<T> {
        let mut known: HashMap<String, std::result::Result<Rows, String>> = HashMap::new();
        for _ in 0..6 {
            let mut missing: Vec<String> = Vec::new();
            let out = f(&mut |sql: &str| match known.get(sql) {
                Some(r) => r.clone(),
                None => {
                    if !missing.iter().any(|m| m == sql) {
                        missing.push(sql.to_string());
                    }
                    Ok(Vec::new())
                }
            });
            if missing.is_empty() {
                return Ok(out);
            }
            let results = self.client.execute_each(&missing).await?;
            for (sql, r) in missing.into_iter().zip(results) {
                known.insert(sql, r.map(|r| r.rows));
            }
        }
        Err(Error::State("la lectura del catálogo no terminó".into()))
    }
}

/// Tables, views and triggers, without SQLite's, Litestream's and libSQL's
/// own (the vector indexes' shadow tables included), by name, then type (a
/// table and a trigger may share a name): the order `list_objects_page`
/// pages.
fn list_objects_sql() -> String {
    format!(
        "SELECT {} FROM sqlite_master m
 WHERE m.type IN ('table', 'view', 'trigger') AND {}
 ORDER BY m.name, m.type",
        objects_page::COLUMNS,
        objects_page::not_internal(NOT_LIBSQL)
    )
}

/// Litestream's and libSQL's own tables, on top of SQLite's.
const NOT_LIBSQL: &str =
    "m.name NOT LIKE '\\_litestream\\_%' ESCAPE '\\' AND m.name NOT LIKE 'libsql\\_%' ESCAPE '\\'";

/// The rows of a query of [`objects_page::COLUMNS`].
fn object_rows(r: &StmtResult) -> Vec<(String, String, Option<String>, String)> {
    r.rows
        .iter()
        .filter_map(|row| {
            Some((
                text(row.first()?)?,
                text(row.get(1)?)?,
                row.get(2).and_then(text),
                row.get(3).and_then(text).unwrap_or_default(),
            ))
        })
        .collect()
}

/// Why the process list and cancelling don't apply, in Spanish (for the
/// error and the docs).
const NO_PROCESSES: &str = "libSQL / Turso no expone las conexiones ni las consultas en curso: cada pedido Hrana es independiente y el servidor no tiene una vista ni una API para listarlas o cancelarlas";

#[async_trait]
impl Session for LibsqlSession {
    /// "Verificar sintaxis": each query and DML statement goes to the
    /// server's `describe` (prepared, never stepped). DDL and PRAGMAs
    /// aren't sent.
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        use dbine_driver::syntax::{issue_from, units_to_check};
        let d = ScriptDialect {
            bracket_idents: true,
            ..ScriptDialect::generic()
        };
        let units = dbine_driver::sql::split_script(sql, &d);
        let mut report = dbine_driver::SyntaxReport::default();
        let deadline = dbine_driver::syntax::Deadline::start();
        for (i, u) in units_to_check(&units, &d, CHECKED) {
            if !report.in_time(deadline, i) {
                continue;
            }
            let issue = match self.client.describe(&u.text).await? {
                Some(Ok(_)) => None,
                Some(Err(e)) => issue_from(i, &u.text, 0, step_error(e, true), is_syntax)?,
                None => return Err(Error::Query("el servidor no respondió".into())),
            };
            report.parsed(i, issue);
        }
        Ok(report)
    }

    async fn server_version(&mut self) -> Result<String> {
        let sqlite = self.client.execute("SELECT sqlite_version()").await?;
        let sqlite = sqlite
            .rows
            .first()
            .and_then(|r| r.first())
            .and_then(text)
            .unwrap_or_default();
        Ok(match self.client.version().await {
            Some(v) => format!("libSQL ({v}) · SQLite {sqlite}"),
            None => format!("libSQL · SQLite {sqlite}"),
        })
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["main".into()])
    }

    /// What `pragma_function_list` lists on the server (libSQL's own
    /// functions and the extensions it loads included), with the SQLite
    /// catalog's argument names; the static catalog for the server's SQLite
    /// version where the pragma isn't there (see the SQLite driver's
    /// `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        match self.client.execute(sqlite_functions::LIST).await {
            Ok(r) => {
                let version = r
                    .rows
                    .first()
                    .and_then(|row| row.get(3))
                    .and_then(text)
                    .unwrap_or_default();
                let rows: Vec<(String, String, i64)> = r
                    .rows
                    .iter()
                    .filter_map(|row| {
                        Some((text(row.first()?)?, text(row.get(1)?)?, int(row.get(2)?)))
                    })
                    .collect();
                Ok(sqlite_functions::from_server(&rows, &version))
            }
            Err(e) => {
                tracing::debug!("libsql: pragma_function_list unavailable: {e}");
                let r = self.client.execute("SELECT sqlite_version()").await?;
                let version = r
                    .rows
                    .first()
                    .and_then(|row| row.first())
                    .and_then(text)
                    .unwrap_or_default();
                Ok(static_catalog(&version))
            }
        }
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let r = self.client.execute(&list_objects_sql()).await?;
        Ok(object_rows(&r)
            .into_iter()
            .map(|(ty, name, tbl, sql)| objects_page::object(&ty, name, tbl, &sql))
            .collect())
    }

    /// SQLite's page query ([`objects_page`]) over Hrana, names and
    /// patterns as arguments. Names fold with the server's `lower()`, which
    /// folds only ASCII: a function can't be registered on a server.
    async fn list_objects_page(&mut self, query: &ObjectQuery) -> Result<ObjectPage> {
        let Some(page) = objects_page::page_query(query, "lower", NOT_LIBSQL) else {
            return Ok(ObjectPage::default());
        };
        let r = self.client.execute_args(&page.sql, &page.params).await?;
        Ok(page.page(object_rows(&r)))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let sql = format!(
            "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info({}, {}) ORDER BY cid",
            lit(&obj.name),
            lit(obj.schema().unwrap_or("main"))
        );
        let r = self.client.execute(&sql).await?;
        let pk_count = r.rows.iter().filter(|row| int(&row[4]) > 0).count();
        Ok(r.rows
            .iter()
            .map(|row| {
                let data_type = text(&row[1]).unwrap_or_default();
                let pk = int(&row[4]);
                ColumnInfo {
                    name: text(&row[0]).unwrap_or_default(),
                    // A lone INTEGER PRIMARY KEY is the rowid alias.
                    auto_increment: pk > 0
                        && pk_count == 1
                        && data_type.eq_ignore_ascii_case("INTEGER"),
                    data_type,
                    nullable: int(&row[2]) == 0 && pk == 0,
                    default_value: text(&row[3]),
                    primary_key: pk > 0,
                }
            })
            .collect())
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let ty = match obj.kind.as_str() {
            kinds::TABLE | schema::VIRTUAL_TABLE => "table",
            kinds::VIEW => "view",
            kinds::TRIGGER => "trigger",
            _ => return Ok(None),
        };
        let master = match obj.schema() {
            Some(s) => format!("{}.sqlite_master", quote_ident(Quote::Double, s)),
            None => "sqlite_master".to_string(),
        };
        let sql = format!(
            "SELECT sql FROM {master} WHERE type = '{ty}' AND name = '{}'",
            obj.name.replace('\'', "''")
        );
        let r = self.client.execute(&sql).await?;
        Ok(r.rows.first().and_then(|row| row.first()).and_then(text))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        select_top(Quote::Double, Limit::Limit, obj.schema(), &obj.name, limit)
    }

    /// The whole script in one round trip (a Hrana batch that stops at the
    /// first error). The server sends every row; `max_rows` only limits
    /// what's converted and kept, the rest only counted. No stop at the
    /// display cap: the whole response has already arrived.
    async fn execute(&mut self, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        if self.read_only {
            if let Some(kw) = dbine_driver::read_only::first_write(sql) {
                return Err(Error::Query(format!(
                    "La conexión es de solo lectura: no se permite {kw}."
                )));
            }
        }
        let stmts = split_script(sql);
        if stmts.is_empty() {
            return Ok(());
        }
        let begin: Vec<bool> = stmts
            .iter()
            .map(|s| self.manual && opens_transaction(s))
            .collect();
        let res = self
            .client
            .script(&stmts, &begin, kept(max_rows, out))
            .await;
        self.notices(out);
        let (results, error) = res?;
        for r in results {
            push_result(r, max_rows, out);
        }
        match error {
            Some((_, e)) => Err(step_error(e, stmts.len() == 1)),
            None => Ok(()),
        }
    }

    /// One statement, checked by the server (`describe`) to be a read and
    /// run between `BEGIN` and `ROLLBACK` on a stream of its own (see
    /// `hrana::Client::run_read_only`). Transaction control, ATTACH,
    /// DETACH and VACUUM are refused here first: they would leave or
    /// outlive that transaction.
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let stmts = split_script(statement);
        match stmts.len() {
            0 => {
                return Err(Error::Query(
                    "No hay ninguna sentencia que ejecutar.".into(),
                ))
            }
            1 => {}
            _ => {
                return Err(Error::Query(
                    "Una lectura admite una sola sentencia.".into(),
                ))
            }
        }
        const OUTSIDE: &[&str] = &[
            "begin",
            "commit",
            "end",
            "rollback",
            "savepoint",
            "release",
            "attach",
            "detach",
            "vacuum",
        ];
        if let Some(kw) = leading_keyword(&stmts[0], &ScriptDialect::generic())
            .filter(|k| OUTSIDE.contains(&k.as_str()))
        {
            return Err(Error::Query(format!(
                "Una lectura no admite {}.",
                kw.to_uppercase()
            )));
        }
        match self
            .client
            .run_read_only(statement, kept(max_rows, out))
            .await?
        {
            Ok(r) => {
                push_result(r, max_rows, out);
                Ok(())
            }
            Err(e) => Err(step_error(e, true)),
        }
    }

    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        Ok(self
            .client
            .autocommit
            .map(|on| if on { TxState::Idle } else { TxState::Open }))
    }

    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if !on && !self.client.v3 {
            return Err(Error::Unsupported("este servidor libSQL no informa transacciones (necesita Hrana 3): usá BEGIN y COMMIT".into()));
        }
        // On: a transaction still open is committed (the UI asks Commit /
        // Rollback first), so later statements don't join it.
        if on && self.client.v3 && self.client.autocommit == Some(false) {
            self.client.end_transaction("COMMIT").await?;
        }
        self.manual = !on;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.client.end_transaction("COMMIT").await
    }

    async fn rollback(&mut self) -> Result<()> {
        self.client.end_transaction("ROLLBACK").await
    }

    /// `EXPLAIN QUERY PLAN` per statement, as in SQLite: no costs nor row
    /// counts; with `analyze` the script runs and the plans are still the
    /// estimated ones.
    async fn explain(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if analyze {
            out.messages
                .push("libSQL no mide cifras reales: se muestran los planes estimados.".into());
        }
        if analyze && self.read_only {
            if let Some(kw) = dbine_driver::read_only::first_write(sql) {
                return Err(Error::Query(format!(
                    "La conexión es de solo lectura: no se permite {kw}."
                )));
            }
        }
        for stmt in split_script(sql) {
            if plan::explainable(&stmt) {
                let r = self
                    .client
                    .execute(&format!("EXPLAIN QUERY PLAN {stmt}"))
                    .await?;
                let rows: Vec<(i64, i64, String)> = r
                    .rows
                    .iter()
                    .map(|row| {
                        (
                            int(&row[0]),
                            int(&row[1]),
                            row.get(3).and_then(text).unwrap_or_default(),
                        )
                    })
                    .collect();
                out.plans.push(plan::query_plan(&stmt, &rows));
            } else if !analyze {
                out.messages
                    .push(format!("Sin plan (no se ejecutó): {}", plan::short(&stmt)));
            }
            if analyze {
                let r = self.client.execute(&stmt).await;
                self.notices(out);
                push_result(r?, max_rows, out);
            }
        }
        Ok(())
    }

    /// The cell editor's foreign-key list, as SQLite's: `LOWER(…) LIKE
    /// LOWER(…)`, the search one string literal.
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<dbine_driver::LookupRow>> {
        dbine_driver::lookup::sql_lookup(
            self,
            "sqlite",
            table,
            key_columns,
            label_column,
            search,
            limit,
        )
        .await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        self.replay(|q| schema::read_schema_with(q))
            .await?
            .map_err(Error::Query)
    }

    /// One cell by its row's key (see [`dbine_driver::cell`]). Hrana
    /// statements here take no bound values: the key goes as SQLite's
    /// literals, as the typed update script writes it (bytes as `X'…'`).
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        let table = dbine_driver::cell::table_sql(Quote::Double, &req.table);
        dbine_driver::cell::sql_cell_value(self, req, Quote::Double, &table, &|c, v| {
            Ok(vector::scripts::typed_key_literal(
                vector::Engine::Libsql,
                &req.types,
                c,
                v,
            ))
        })
        .await
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        let name = table.name.clone();
        self.replay(|q| index_usage::report_with(q, &name))
            .await?
            .map_err(Error::Query)
            .map(Some)
    }

    /// From `sqlite_stat1` when `ANALYZE` has run; otherwise none (see
    /// `dbine_driver_sqlite::stats`). No comments on objects, as in SQLite.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.replay(|q| stats::row_estimates_with(q))
            .await?
            .map_err(Error::Query)
    }

    /// libSQL's server (sqld, Turso) has no view or API of the connections or running statements.
    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        Err(Error::Unsupported(NO_PROCESSES.into()))
    }

    async fn cancel_query(&mut self, _id: &str) -> Result<()> {
        Err(Error::Unsupported(NO_PROCESSES.into()))
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        let mut p = self
            .replay(|q| properties::read(q, database, Flavor::Libsql))
            .await?;
        p.info.insert(
            0,
            dbine_driver::PropertyInfo {
                group: String::new(),
                label: "URL".into(),
                value: self.client.base().to_string(),
            },
        );
        Ok(p)
    }

    /// SQLite's PRAGMAs, build options and modules over HTTP, with the
    /// server's own version (`/version`) and the SQLite it's based on.
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        let mut out = self
            .replay(|q| dbine_driver_sqlite::settings::read(q, database, Flavor::Libsql))
            .await?;
        let sqlite = std::mem::take(&mut out.version);
        out.version = self
            .client
            .version()
            .await
            .unwrap_or_else(|| sqlite.clone());
        out.edition = Some(if sqlite.is_empty() {
            "libSQL".into()
        } else {
            format!("libSQL (SQLite {sqlite})")
        });
        Ok(out)
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "La conexión es de solo lectura: no se permite cambiar las propiedades de la base."
                    .into(),
            ));
        }
        let statements = properties::alter(Flavor::Libsql, database, changes)?;
        for (i, sql) in statements.iter().enumerate() {
            if let Err(e) = self.client.execute(sql).await {
                return Err(if i == 0 {
                    e
                } else {
                    Error::Query(format!(
                        "se aplicaron {i} de {} cambios; falló: {sql}\n{e}",
                        statements.len()
                    ))
                });
            }
        }
        Ok(())
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        let mut snap = self.replay(|q| sqlite_monitor::pragma_snapshot(q)).await?;
        let version = self.client.version().await;
        snap.info
            .insert(0, ("URL".into(), self.client.base().to_string()));
        if let Some(v) = version {
            snap.info.insert(1, ("Servidor".into(), v));
        }
        // "no es un servidor" is the local file's note; this one is remote.
        snap.notes
            .retain(|n| !n.starts_with("SQLite no es un servidor"));
        snap.notes.insert(
            0,
            "libSQL no expone CPU, memoria ni sesiones por SQL: en Turso, el uso (filas leídas y escritas, \
             almacenamiento) está en la consola o en la API de la plataforma."
                .into(),
        );
        Ok(snap)
    }

    /// Typed cells through a streaming Hrana 3 cursor (see [`transfer`]).
    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        transfer::read_batches(self, spec, sink).await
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
        let tx = self.client.v3;
        dbine_driver::write::staged_write(
            self,
            dbine_driver::write::StageFlavor::Sqlite,
            spec,
            columns,
            source,
            progress,
            tx,
        )
        .await
    }
}

/// The static catalog, when the server won't list its functions (a host
/// that restricts the pragma): SQLite's and libSQL's vector functions, for
/// its `version` (libSQL reports its SQLite base).
fn static_catalog(version: &str) -> Vec<dbine_driver::FunctionInfo> {
    let mut out = sqlite_functions::fallback(version);
    out.extend(dbine_driver::functions::parse_catalog(
        sqlite_functions::LIBSQL,
        Some(version),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_syntax_messages() {
        assert!(
            is_syntax(&ScriptError::new("near \"from\": syntax error"))
                && is_syntax(&ScriptError::new("incomplete input"))
                && is_syntax(&ScriptError::new("unrecognized token: \"'abc\""))
        );
        assert!(!is_syntax(&ScriptError::new("no such table: x")));
    }

    /// The rows past the cap the server sent count toward an exact total,
    /// as when every row was converted; a sink keeps converting them all.
    #[test]
    fn skipped_rows_keep_the_total_exact() {
        let r = StmtResult {
            cols: vec![("id".into(), "INTEGER".into())],
            rows: (0..3).map(|i| vec![serde_json::json!(i)]).collect(),
            skipped: 7,
            affected: 0,
        };
        let mut out = QueryOutcome::default();
        push_result(r, 3, &mut out);
        let s = &out.results[0];
        assert_eq!(
            (s.rows.len(), s.total_rows, s.truncated, s.total_exact),
            (3, 10, true, true)
        );
        assert_eq!(kept(5_000, &out), 5_000);
        struct Rows;
        impl dbine_driver::RowSink for Rows {
            fn begin(&mut self, _: usize, _: &[ResultColumn]) -> std::io::Result<()> {
                Ok(())
            }
            fn row(&mut self, _: usize, _: &[serde_json::Value]) -> std::io::Result<()> {
                Ok(())
            }
        }
        let out = QueryOutcome {
            sink: Some(dbine_driver::RowSinkRef(Arc::new(std::sync::Mutex::new(
                Rows,
            )))),
            ..Default::default()
        };
        assert_eq!(kept(5_000, &out), usize::MAX);
    }

    /// A PRAGMA can act while it's prepared, and DDL is never sent.
    #[test]
    fn only_queries_and_dml_are_described() {
        for w in ["pragma", "create", "alter", "attach", "vacuum", "drop"] {
            assert!(!CHECKED.contains(&w), "{w}");
        }
    }

    /// A sync refuses a vector index libSQL can't make only when it makes
    /// or changes it: one the table already has stays as the server has it.
    #[test]
    fn sync_checks_the_vector_indexes_it_makes() {
        use dbine_driver::{ColumnDef, IndexDef, TableChange, VectorIndex};
        let t = |metric: &str| TableSchema {
            name: "docs".into(),
            columns: vec![
                ColumnDef {
                    name: "id".into(),
                    data_type: "INTEGER".into(),
                    ..Default::default()
                },
                ColumnDef {
                    name: "bits".into(),
                    data_type: "F1BIT_BLOB(8)".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: vec![IndexDef {
                name: "docs_bits".into(),
                columns: vec!["bits".into()],
                vector: Some(VectorIndex {
                    metric: Some(metric.into()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let d = drivers().pop().unwrap();
        // An L2 index on 1-bit vectors already there (made by hand): a new
        // column doesn't touch it.
        let mut wider = t("l2");
        wider.columns.push(ColumnDef {
            name: "note".into(),
            data_type: "TEXT".into(),
            nullable: true,
            ..Default::default()
        });
        d.sync_script(&[TableChange::Alter {
            old: t("l2"),
            new: wider,
        }])
        .unwrap();
        // Making one is refused, with why.
        let e = d
            .sync_script(&[TableChange::Alter {
                old: t("cosine"),
                new: t("l2"),
            }])
            .unwrap_err()
            .to_string();
        assert!(e.contains("«docs_bits»") && e.contains("1 bit"), "{e}");
        assert!(d
            .sync_script(&[TableChange::Create { table: t("l2") }])
            .is_err());
        assert!(d
            .table_ddl(
                &t("l2"),
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                }
            )
            .is_err());
        // Without the indexes, the table alone is fine.
        d.table_ddl(
            &t("l2"),
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
    }

    /// An L2 index on 1-bit vectors a libSQL server already holds (it takes
    /// one made by hand) is scripted as it is, with a warning: a clone, a
    /// script export, a same-engine migration and a compare's copy of its
    /// table don't fail on it. The designer still can't make one, nor a
    /// sync turn a column under one into 1-bit vectors.
    #[test]
    fn an_index_the_server_holds_is_scripted() {
        use dbine_driver::{ColumnDef, IndexDef, TableChange, VectorIndex};
        let held = |ty: &str| {
            let v = VectorIndex {
                metric: Some("l2".into()),
                ..Default::default()
            };
            TableSchema {
                name: "docs".into(),
                columns: vec![ColumnDef {
                    name: "bits".into(),
                    data_type: ty.into(),
                    nullable: true,
                    ..Default::default()
                }],
                indexes: vec![IndexDef {
                    name: "docs_bits".into(),
                    columns: vec!["bits".into()],
                    // As the catalog read gives it.
                    options: [(
                        schema::VECTOR_OPTION.to_string(),
                        schema::vector_index_sql("bits", &v),
                    )]
                    .into(),
                    vector: Some(v),
                    ..Default::default()
                }],
                ..Default::default()
            }
        };
        let d = drivers().pop().unwrap();
        let all = DdlParts {
            create: true,
            indexes: true,
            ..Default::default()
        };
        let ddl = d.table_ddl(&held("F1BIT_BLOB(8)"), all).unwrap();
        assert!(
            ddl.contains("-- El índice vectorial «docs_bits» mide con distancia L2")
                && ddl.contains("libsql_vector_idx(\"bits\", 'metric=l2')"),
            "{ddl}"
        );
        let s = d
            .sync_script(&[TableChange::Create {
                table: held("F1BIT_BLOB(8)"),
            }])
            .unwrap();
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
        // Renamed in the designer: the same index, made again.
        let mut renamed = held("F1BIT_BLOB(8)");
        renamed.indexes[0].name = "docs_bits2".into();
        let s = d
            .sync_script(&[TableChange::Alter {
                old: held("F1BIT_BLOB(8)"),
                new: renamed,
            }])
            .unwrap();
        assert!(
            s.statements.iter().any(|x| x.contains("\"docs_bits2\"")),
            "{:?}",
            s.statements
        );
        // Its column turned into 1-bit vectors under it: a new L2 index on
        // them, refused.
        let e = d
            .sync_script(&[TableChange::Alter {
                old: held("F32_BLOB(8)"),
                new: held("F1BIT_BLOB(8)"),
            }])
            .unwrap_err()
            .to_string();
        assert!(e.contains("«docs_bits»") && e.contains("1 bit"), "{e}");
        // The designer's own (no catalog key) stays refused.
        let mut made = held("F1BIT_BLOB(8)");
        made.indexes[0].options.clear();
        assert!(d.table_ddl(&made, all).is_err());
    }

    /// Without the server's list, the static catalog keeps libSQL's vector
    /// functions (from the libSQL that has them).
    #[test]
    fn the_static_catalog_has_the_vector_functions() {
        let c = static_catalog("3.47.0");
        for n in ["abs", "vector32", "vector_extract", "vector_top_k"] {
            assert!(c.iter().any(|f| f.name == n), "{n}");
        }
        assert!(!static_catalog("3.44.0")
            .iter()
            .any(|f| f.name == "vector32"));
    }

    /// Through an SSH tunnel an https URL checks the real server's name.
    #[test]
    fn a_tunnel_keeps_the_servers_name() {
        let mut cfg = ConnectionConfig {
            host: "libsql://127.0.0.1:40000".into(),
            ..Default::default()
        };
        cfg.options.insert(
            dbine_driver::TUNNEL_ORIGIN_HOST.into(),
            "db-org.turso.io".into(),
        );
        let (url, _) = tls_http::tunnel(
            &cfg,
            hrana::http_url(&cfg.host).unwrap(),
            reqwest::Client::builder(),
        );
        assert_eq!(url, "https://db-org.turso.io:40000");
    }

    #[test]
    fn scripts_split_like_sqlite() {
        let s = split_script(
            "CREATE TABLE t (a TEXT DEFAULT ';');
             -- a comment; with a semicolon
             CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE t SET a = 'x;y'; SELECT 1; END;
             /* only a comment */;
             SELECT * FROM t",
        );
        assert_eq!(s.len(), 3, "{s:?}");
        assert!(
            s[1].starts_with("-- a comment") && s[1].ends_with("END"),
            "{:?}",
            s[1]
        );
        assert_eq!(s[2], "SELECT * FROM t");
        assert!(split_script("  ;; -- nada\n").is_empty());
    }

    #[test]
    fn writes_open_transactions_and_reads_dont() {
        assert!(
            opens_transaction("insert into t values (1)")
                && opens_transaction("/* x */ create table t (a)")
        );
        assert!(
            !opens_transaction("select 1")
                && !opens_transaction("BEGIN")
                && !opens_transaction("commit")
                && !opens_transaction("vacuum")
        );
    }

    #[test]
    fn errors_carry_code_and_line() {
        let e = step_error(
            hrana::StepError {
                message: "syntax error around L2:7: `selec`".into(),
                code: Some("SQL_PARSE_ERROR".into()),
            },
            true,
        );
        let e = e.to_script_error();
        assert_eq!(
            (e.code.as_deref(), e.line),
            (Some("SQL_PARSE_ERROR"), Some(2))
        );
    }

    #[test]
    fn info_is_sqlite_flavoured() {
        let i = info();
        assert_eq!((i.id, i.dialect), ("libsql", "sqlite"));
        assert!(i.fields.iter().any(|f| f.key == "auth_token" && f.secret));
    }

    #[test]
    fn sync_adds_in_place_and_rebuilds_the_rest() {
        use dbine_driver::{ColumnDef, KeyDef, TableChange};
        let col = |n: &str, t: &str, null: bool| ColumnDef {
            name: n.into(),
            data_type: t.into(),
            nullable: null,
            ..Default::default()
        };
        let old = TableSchema {
            name: "t".into(),
            columns: vec![col("id", "INTEGER", false), col("n", "TEXT", true)],
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            ..Default::default()
        };
        let mut new = old.clone();
        new.columns.push(col("e", "TEXT", true));
        let s = sync_script(&[TableChange::Alter {
            old: old.clone(),
            new,
        }])
        .unwrap();
        assert_eq!(
            s.statements,
            ["ALTER TABLE \"t\" ADD COLUMN \"e\" TEXT NULL;"]
        );
        let mut new = old.clone();
        new.columns[1].nullable = false;
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        // The rebuild, between SQLite's PRAGMAs for it (foreign keys off, legacy rename).
        assert_eq!(s.statements.len(), 3, "{:?}", s.statements);
        assert!(s.statements[0].starts_with("PRAGMA foreign_keys = OFF;"));
        assert!(s.statements[1].contains("INSERT INTO \"t__dbine_new\" (\"id\", \"n\") SELECT \"id\", \"n\" FROM \"t\";\nDROP TABLE \"t\";\nALTER TABLE \"t__dbine_new\" RENAME TO \"t\";"), "{}", s.statements[1]);
    }
}
