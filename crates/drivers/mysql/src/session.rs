//! One live connection. Catalog lookups try `information_schema` first
//! and fall back to `SHOW` statements; a variant that lacks one catalog
//! (routines, triggers, materialized views…) still lists what it has.

use crate::cells::{cell, is_binary, may_be_vector, result_column, value_text, vector_cell};
use crate::plan::{self, Flavor, StmtKind};
use crate::{err, stmt_err, Variant};
use dbine_driver::sql::{leading_keyword, quote_ident, select_top, Limit, Quote};
use dbine_driver::{
    async_trait, kinds, BoundStatement, ColumnDef, ColumnInfo, DbObject, Error, ForeignKeyDef,
    IndexDef, KeyDef, Message, MessageLevel, MonitorSnapshot, ObjectPage, ObjectQuery, ObjectRef,
    ParamValue, Plan, QueryOutcome, Result, ScriptError, ScriptStatement, Session, StatementKind,
    TableSchema, TxState,
};
use mysql_async::consts::StatusFlags;
use mysql_async::prelude::Queryable;
use mysql_async::QueryResult;
use mysql_async::{Conn, Opts, Row};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

/// An interactive read that stops at the display cap
/// ([`QueryOutcome::stop_at_cap`]): the server sends no more than `{n}`
/// (the cap + 1) rows of a top-level SELECT and stops there, its cursor
/// closed and the session (transaction included) as it was. The query's own
/// LIMIT wins, a lower limit the session set stays, and the session's value
/// comes back after the run ([`UNCAP_SELECTS`]). Subqueries, `INSERT …
/// SELECT`, `SHOW` and routines aren't limited: their rows past the cap are
/// only counted. Not `LEAST`: MySQL gives -1 for the unsigned default
/// (2^64 - 1), and the variable takes only an integer (hence the CAST).
pub(crate) const CAP_SELECTS: &str = "SET @dbine_select_limit = @@SESSION.sql_select_limit, \
     SESSION sql_select_limit = CAST(IF(@@SESSION.sql_select_limit < {n}, \
     @@SESSION.sql_select_limit, {n}) AS UNSIGNED)";

/// The session's `sql_select_limit` as [`CAP_SELECTS`] found it.
pub(crate) const UNCAP_SELECTS: &str = "SET SESSION sql_select_limit = @dbine_select_limit";

pub struct MySqlSession {
    pub(crate) conn: Conn,
    opts: Opts,
    pub(crate) variant: Variant,
    /// The product the user picked (Aurora, Cloud SQL, VeloDB…); `variant`
    /// is the engine it behaves as.
    pub(crate) product: Variant,
    /// Database and table sizes for the monitor, refreshed once a minute.
    pub(crate) sizes: Option<crate::monitor::Sizes>,
    /// The database the session opened, for engines without `DATABASE()`.
    database: Option<String>,
    /// Set by the interrupter: KILL QUERY on `SLEEP()` returns normally.
    cancelled: Arc<AtomicBool>,
    /// The running profiler, if any.
    profiler: Option<crate::profiler::State>,
    /// The first process-list query this server answered (see `processes`).
    pub(crate) processes_query: usize,
    /// The connection id KILL QUERY targets (it changes on a reconnect).
    conn_id: Arc<AtomicU32>,
    /// Whether this server runs protected reads (`run_read_only`), once asked.
    protected_reads: Option<bool>,
    /// A protected read in flight: the session's access mode before it
    /// (READ ONLY?), to give back. Still set when the call was dropped
    /// half-way; the next call settles it first.
    read_only_pending: Option<bool>,
    /// A cloud sign-in: what it takes to sign a new token for the
    /// connections opened later (reconnect, KILL QUERY), since the one in
    /// `opts` expires.
    pub(crate) relogin: Option<Arc<(dbine_driver::ConnectionConfig, crate::cloud_auth::Spec)>>,
    /// Who signed in with a cloud token, when "Probar" asked.
    pub(crate) identity: Option<String>,
    /// The vector columns of the schemas looked up (see `vectors::SeenColumns`).
    pub(crate) vector_columns: crate::vectors::SeenColumns,
    /// A second connection for those lookups, opened on the first one: the
    /// user's connection keeps its FOUND_ROWS(), ROW_COUNT(), warnings and
    /// Manticore's SHOW META between the user's statements.
    lookups: Option<Conn>,
    /// What the session's `sql_mode` changes in how a script reads:
    /// (`NO_BACKSLASH_ESCAPES`, `ANSI_QUOTES`), read when the connection
    /// opens and then followed from the user's statements' text
    /// ([`crate::sql_mode::change`]), never asked of the server between
    /// them. `None`: a statement set it in a way the text can't tell; read
    /// again when next needed ([`MySqlSession::dialect`]).
    string_modes: Option<(bool, bool)>,
    /// The app ran statements of its own when it opened the session (its
    /// "on connect" setup: SET time_zone, sql_mode…). A new connection
    /// wouldn't have them, so the session fails instead of replacing its
    /// connection: the app opens the next one and runs the setup there.
    pub(crate) setup: bool,
}

/// The connection option the app sets on a session it runs an "on connect"
/// setup in ([`MySqlSession::setup`]).
pub(crate) const SESSION_SETUP: &str = "session_setup";

/// `opts` with a fresh cloud token when the session signs in with one.
pub(crate) async fn fresh_opts(
    opts: &Opts,
    relogin: Option<&(dbine_driver::ConnectionConfig, crate::cloud_auth::Spec)>,
) -> Result<Opts> {
    let Some((cfg, spec)) = relogin else {
        return Ok(opts.clone());
    };
    match crate::cloud_auth::login(cfg, *spec).await? {
        Some(login) => Ok(Opts::from(
            mysql_async::OptsBuilder::from_opts(opts.clone()).pass(Some(login.password)),
        )),
        None => Ok(opts.clone()),
    }
}

/// A string literal for a text-protocol query. Doubling `'` is safe with
/// and without NO_BACKSLASH_ESCAPES; backslashes are escaped for the
/// default mode.
pub(crate) fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

/// Object kind from `information_schema.TABLES.TABLE_TYPE`; `None` for
/// what the explorer doesn't show (sequences, system views).
pub(crate) fn table_kind(table_type: &str) -> Option<&'static str> {
    let t = table_type.to_ascii_uppercase();
    if t == "VIEW" {
        Some(kinds::VIEW)
    } else if t.contains("VIEW") || t == "SEQUENCE" {
        None
    } else {
        // BASE TABLE, SYSTEM VERSIONED (MariaDB), TABLE, EXTERNAL TABLE…
        Some(kinds::TABLE)
    }
}

/// A cell by position.
pub(crate) fn at(r: &Row, i: usize) -> Option<String> {
    r.as_ref(i).and_then(value_text)
}

/// A cell by column name (any of `names`, case-insensitive).
pub(crate) fn named(r: &Row, names: &[&str]) -> Option<String> {
    let i = r
        .columns_ref()
        .iter()
        .position(|c| names.iter().any(|n| c.name_str().eq_ignore_ascii_case(n)))?;
    at(r, i)
}

impl MySqlSession {
    pub(crate) fn new(conn: Conn, opts: Opts, product: Variant, database: Option<String>) -> Self {
        let conn_id = Arc::new(AtomicU32::new(conn.id()));
        Self {
            conn,
            opts,
            variant: product.base(),
            product,
            sizes: None,
            database,
            cancelled: Arc::default(),
            profiler: None,
            processes_query: 0,
            conn_id,
            protected_reads: None,
            read_only_pending: None,
            relogin: None,
            identity: None,
            vector_columns: Default::default(),
            lookups: None,
            string_modes: None,
            setup: false,
        }
    }

    /// How the server reads this session's scripts now: the mysql CLI's
    /// reading with the session's `sql_mode` (no backslash escapes with
    /// `NO_BACKSLASH_ESCAPES`, "…" names with `ANSI_QUOTES`). The split
    /// and the read-only check both use it. From what the session knows,
    /// with no round trip; only after a statement that set the mode in a
    /// way its text can't tell (`SET sql_mode = @saved`, `= DEFAULT`, a
    /// prepared statement) is it read again here, which resets what the
    /// user's next statement could read (`FOUND_ROWS()`, `ROW_COUNT()`, the
    /// warnings): the server offers no way to read a session variable
    /// without that.
    pub(crate) async fn dialect(&mut self) -> dbine_driver::ScriptDialect {
        let (no_backslash, ansi_quotes) = match self.string_modes {
            Some(m) => m,
            None => self.read_string_modes().await,
        };
        crate::script_dialect_with(self.variant, no_backslash, ansi_quotes)
    }

    /// The session's string modes, asked of the server: when the
    /// connection opens (before any statement of the user's), and when a
    /// statement left them unknown. A server that can't say: neither.
    pub(crate) async fn read_string_modes(&mut self) -> (bool, bool) {
        let mode = self
            .conn
            .query_first::<String, _>("SELECT @@SESSION.sql_mode")
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        let m = crate::sql_mode::string_modes(&mode);
        self.string_modes = Some(m);
        m
    }

    /// Follow what `sql` did to the session's `sql_mode`, from its text
    /// (read as the session read it before). A literal value counts only
    /// when the run went through: a statement that failed may have left
    /// the mode as it was.
    fn follow_sql_mode(&mut self, sql: &str, ran: bool) {
        let Some((nbe, ansi)) = self.string_modes else {
            return;
        };
        let before = crate::script_dialect_with(self.variant, nbe, ansi);
        self.string_modes = match crate::sql_mode::change(sql, &before) {
            crate::sql_mode::ModeChange::Keeps => Some((nbe, ansi)),
            crate::sql_mode::ModeChange::To(n, a) if ran => Some((n, a)),
            _ => None,
        };
    }

    pub(crate) async fn rows(&mut self, sql: &str) -> Result<Vec<Row>> {
        self.conn.query::<Row, _>(sql).await.map_err(err)
    }

    /// Rows of an optional catalog query: empty when the engine lacks it.
    pub(crate) async fn optional_rows(&mut self, sql: &str) -> Vec<Row> {
        match self.rows(sql).await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("{:?}: {sql}: {e}", self.variant);
                Vec::new()
            }
        }
    }

    pub(crate) async fn current_database(&mut self) -> Option<String> {
        match self.rows("SELECT DATABASE()").await {
            Ok(rows) => rows
                .first()
                .and_then(|r| at(r, 0))
                .or_else(|| self.database.clone()),
            Err(_) => self.database.clone(),
        }
    }

    /// Tables and views: information_schema, else `SHOW FULL TABLES`,
    /// else `SHOW TABLES` (all tables).
    async fn relations(&mut self, db: &str) -> Result<Vec<DbObject>> {
        let obj = |kind: &str, name: String| DbObject {
            kind: kind.into(),
            schema: None,
            name,
            parent: None,
        };
        if self.variant != Variant::Manticore {
            let sql = format!(
                "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = {}",
                lit(db)
            );
            match self.rows(&sql).await {
                Ok(rows) if !rows.is_empty() => {
                    return Ok(rows
                        .iter()
                        .filter_map(|r| {
                            Some(obj(table_kind(&at(r, 1).unwrap_or_default())?, at(r, 0)?))
                        })
                        .collect())
                }
                Ok(_) => {}
                Err(e) => tracing::debug!("{:?}: information_schema.TABLES: {e}", self.variant),
            }
            match self.rows("SHOW FULL TABLES").await {
                Ok(rows) => {
                    return Ok(rows
                        .iter()
                        .filter_map(|r| {
                            Some(obj(table_kind(&at(r, 1).unwrap_or_default())?, at(r, 0)?))
                        })
                        .collect())
                }
                Err(e) => tracing::debug!("{:?}: SHOW FULL TABLES: {e}", self.variant),
            }
        }
        let rows = self.rows("SHOW TABLES").await?;
        Ok(rows
            .iter()
            .filter_map(|r| Some(obj(kinds::TABLE, at(r, 0)?)))
            .collect())
    }

    async fn columns_from_info_schema(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let schema = match obj.schema() {
            Some(s) => lit(s),
            None => match self.current_database().await {
                Some(db) => lit(&db),
                None => "DATABASE()".into(),
            },
        };
        let sql = format!(
            "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_KEY, EXTRA, COLUMN_DEFAULT
             FROM information_schema.COLUMNS
             WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {}
             ORDER BY ORDINAL_POSITION",
            lit(&obj.name)
        );
        Ok(self
            .rows(&sql)
            .await?
            .iter()
            .map(|r| {
                let extra = at(r, 4).unwrap_or_default().to_ascii_lowercase();
                ColumnInfo {
                    name: at(r, 0).unwrap_or_default(),
                    data_type: at(r, 1).unwrap_or_default(),
                    nullable: at(r, 2).is_none_or(|n| n.eq_ignore_ascii_case("YES")),
                    primary_key: at(r, 3).as_deref() == Some("PRI"),
                    auto_increment: extra.contains("auto_increment"),
                    default_value: at(r, 5),
                }
            })
            .collect())
    }

    /// `DESCRIBE`: Field/Type/Null/Key/Default/Extra on MySQL; other
    /// engines rename or drop some of them.
    async fn columns_from_describe(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let t = dbine_driver::sql::qualified_name(Quote::Backtick, obj.schema(), &obj.name);
        Ok(self
            .rows(&format!("DESCRIBE {t}"))
            .await?
            .iter()
            .map(|r| {
                let key = named(r, &["Key"]).unwrap_or_default().to_ascii_uppercase();
                let extra = named(r, &["Extra", "Properties"])
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                ColumnInfo {
                    name: named(r, &["Field", "Column", "column_name", "Name"]).unwrap_or_default(),
                    data_type: named(r, &["Type", "data_type"]).unwrap_or_default(),
                    nullable: named(r, &["Null", "is_nullable"])
                        .is_none_or(|n| n.eq_ignore_ascii_case("YES")),
                    primary_key: key.starts_with("PRI"),
                    auto_increment: extra.contains("auto_increment"),
                    default_value: named(r, &["Default", "default"]),
                }
            })
            .collect())
    }

    /// `SHOW CREATE <what> <name>`, reading the column that holds the DDL.
    pub(crate) async fn show_create(
        &mut self,
        what: &str,
        obj: &ObjectRef,
        column: &str,
    ) -> Result<Option<String>> {
        let q = dbine_driver::sql::qualified_name(Quote::Backtick, obj.schema(), &obj.name);
        let rows = self.rows(&format!("SHOW CREATE {what} {q}")).await?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        // NULL when the login lacks the privilege to see a routine's body.
        Ok(named(row, &[column]).or_else(|| {
            // Emulations name the column differently; the DDL is the last one
            // that starts with CREATE.
            (0..row.len())
                .rev()
                .filter_map(|i| at(row, i))
                .find(|s| s.trim_start().to_uppercase().starts_with("CREATE"))
        }))
    }

    async fn run(&mut self, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        self.run_counted(sql, max_rows, out, &mut Vec::new()).await
    }

    /// [`Self::run`], noting in `sets`, per result set the run finished,
    /// whether it had columns.
    async fn run_counted(
        &mut self,
        sql: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
        sets: &mut Vec<bool>,
    ) -> Result<()> {
        // An interactive read: the server sends no more than the cap + 1
        // rows, the last one only telling there are more.
        let capped = out.stop_at_cap
            && out.sink.is_none()
            && self.variant.caps_selects()
            && self.cap_selects(max_rows).await;
        let from = self.query_tables(sql);
        let names = self.statement_names(sql);
        let hints = VectorHints::new(&self.vector_columns, self.variant, from, names);
        let read = match self.conn.query_iter(sql).await {
            Ok(result) => read_results(result, sql, max_rows, out, &hints, sets).await,
            Err(e) => Err(stmt_err(sql, e)),
        };
        let (warned, pending) = match read {
            Ok(read) => read,
            Err(e) => {
                if capped {
                    self.uncap_selects().await;
                }
                return Err(e);
            }
        };
        // The warnings first: the SET that puts the limit back clears them.
        self.report_warnings(warned, out).await;
        if capped {
            // Before the catalog lookups, which the limit would cut.
            self.uncap_selects().await;
        }
        self.settle_vectors(out, pending).await;
        Ok(())
    }

    /// Limit what a SELECT sends the client to `max_rows` + 1 rows (see
    /// [`CAP_SELECTS`]). Whether it took.
    async fn cap_selects(&mut self, max_rows: usize) -> bool {
        let sql = CAP_SELECTS.replace("{n}", &(max_rows as u64 + 1).to_string());
        match self.conn.query_drop(sql).await {
            Ok(()) => true,
            Err(e) => {
                // The run reads its whole result, as an unarmed one.
                tracing::debug!("{:?}: sql_select_limit: {e}", self.variant);
                false
            }
        }
    }

    /// The session's own `sql_select_limit` back (see [`CAP_SELECTS`]).
    async fn uncap_selects(&mut self) {
        if let Err(e) = self.conn.query_drop(UNCAP_SELECTS).await {
            tracing::warn!("{:?}: sql_select_limit not restored: {e}", self.variant);
        }
    }

    /// `sql` sent whole, in one request. The server says what went wrong,
    /// not in which of its statements: the error is placed on the
    /// statement that failed, from how many the run finished (issue #346).
    async fn run_whole(
        &mut self,
        sql: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let mut sets = Vec::new();
        match self.run_counted(sql, max_rows, out, &mut sets).await {
            Err(Error::Statement(se)) => {
                let d = self.dialect().await;
                Err(Error::Statement(Box::new(place_error(sql, &d, &sets, *se))))
            }
            res => res,
        }
    }

    /// The result columns whose vectors the catalog says, once the run is
    /// over (the connection was busy with its rows): their schemas (or the
    /// query's tables) looked up, their headers marked and their cells
    /// written whole.
    pub(crate) async fn settle_vectors(
        &mut self,
        out: &mut QueryOutcome,
        pending: Vec<PendingVector>,
    ) {
        if pending.is_empty() {
            return;
        }
        let mut schemas = std::collections::BTreeSet::new();
        let mut tables = std::collections::BTreeSet::new();
        for p in &pending {
            match &p.place {
                Place::Column { schema, .. } => {
                    if !self.vector_columns.fresh(schema) {
                        schemas.insert(schema.clone());
                    }
                }
                Place::Query { tables: from, .. } => {
                    for (schema, table) in from {
                        if !self.vector_columns.table_fresh(schema, table) {
                            tables.insert((schema.clone(), table.clone()));
                        }
                    }
                }
            }
        }
        for schema in schemas {
            self.look_up_vectors(&schema).await;
        }
        let tables: Vec<(String, String)> = tables.into_iter().collect();
        self.look_up_tables(&tables).await;
        let v = self.variant;
        let seen = &self.vector_columns;
        settle_unknown(out, pending, |place| {
            let known = match place {
                Place::Column {
                    schema,
                    table,
                    column,
                } => seen.known_at(v, schema, table, column),
                Place::Query { tables, column } => seen.known_in(v, tables, column),
            };
            match known {
                crate::vectors::Known::Vector(ty) => crate::vectors::meta(v, &ty).map(|m| (ty, m)),
                _ => None,
            }
        });
    }

    /// A catalog query of the lookups, on their own connection (see
    /// `lookups`); on the user's only when a second one can't be opened.
    /// Empty when the engine can't answer it.
    async fn catalog_lookup_rows(&mut self, sql: &str) -> Vec<Row> {
        if self.lookups.as_ref().is_none_or(Conn::is_disconnected) {
            self.lookups = None;
            if let Ok(opts) = fresh_opts(&self.opts, self.relogin.as_deref()).await {
                match tokio::time::timeout(std::time::Duration::from_secs(10), Conn::new(opts))
                    .await
                {
                    Ok(Ok(c)) => self.lookups = Some(c),
                    Ok(Err(e)) => tracing::debug!("mysql: lookup connection: {e}"),
                    Err(_) => tracing::debug!("mysql: lookup connection: timeout"),
                }
            }
        }
        match self.lookups.as_mut() {
            Some(c) => match c.query::<Row, _>(sql).await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::debug!("{:?}: {sql}: {e}", self.variant);
                    if matches!(e, mysql_async::Error::Io(_) | mysql_async::Error::Driver(_)) {
                        self.lookups = None;
                    }
                    Vec::new()
                }
            },
            None => self.optional_rows(sql).await,
        }
    }

    /// A schema's vector columns, from the catalog (none when it can't say).
    pub(crate) async fn look_up_vectors(&mut self, schema: &str) {
        let mut cols = crate::vectors::SchemaColumns::new();
        let rows = self
            .catalog_lookup_rows(&crate::vectors::columns_query(&lit(schema)))
            .await;
        for r in rows {
            if let (Some(t), Some(c), Some(ty)) = (at(&r, 0), at(&r, 1), at(&r, 2)) {
                if crate::vectors::meta(self.variant, &ty).is_some() {
                    cols.insert((t, c.to_ascii_lowercase()), ty);
                }
            }
        }
        self.vector_columns.insert(schema, cols);
    }

    /// Every column of some tables (schema, table), for the engines whose
    /// result columns don't name their table: GreptimeDB's catalog,
    /// Manticore's DESCRIBE (it has no catalog).
    pub(crate) async fn look_up_tables(&mut self, tables: &[(String, String)]) {
        if self.variant == Variant::Manticore {
            for (schema, table) in tables {
                let sql = format!("DESCRIBE {}", quote_ident(Quote::Backtick, table));
                let cols = self
                    .catalog_lookup_rows(&sql)
                    .await
                    .iter()
                    .filter_map(|r| {
                        Some((
                            named(r, &["Field"])?.to_ascii_lowercase(),
                            named(r, &["Type"])?,
                        ))
                    })
                    .collect();
                self.vector_columns.insert_table(schema, table, cols);
            }
            return;
        }
        let mut by_schema: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (schema, table) in tables {
            by_schema.entry(schema).or_default().push(table);
        }
        for (schema, names) in by_schema {
            let literals: Vec<String> = names.iter().map(|t| lit(&t.to_lowercase())).collect();
            let rows = self
                .catalog_lookup_rows(&crate::vectors::table_columns_query(
                    &lit(schema),
                    &literals,
                ))
                .await;
            let mut found: BTreeMap<String, crate::vectors::TableColumns> = names
                .iter()
                .map(|t| (t.to_lowercase(), Default::default()))
                .collect();
            for r in rows {
                if let (Some(t), Some(c), Some(ty)) = (at(&r, 0), at(&r, 1), at(&r, 2)) {
                    found
                        .entry(t.to_lowercase())
                        .or_default()
                        .insert(c.to_ascii_lowercase(), ty);
                }
            }
            for (table, cols) in found {
                self.vector_columns.insert_table(schema, &table, cols);
            }
        }
    }

    /// The (schema, table)s a SELECT reads, for the engines whose result
    /// columns don't name their table. Manticore has one namespace (`""`);
    /// GreptimeDB's default database is `public`; a StarRocks / Doris
    /// table without a database (none in the session either) is left out.
    fn query_tables(&self, sql: &str) -> Option<Vec<(String, String)>> {
        if !crate::vectors::by_query_tables(self.variant) {
            return None;
        }
        let tables = crate::vectors::from_tables(sql)?;
        Some(
            tables
                .into_iter()
                .filter_map(|(schema, table)| {
                    let schema = match self.variant {
                        Variant::Manticore => String::new(),
                        Variant::GreptimeDb => schema
                            .or_else(|| self.database.clone())
                            .unwrap_or_else(|| "public".into()),
                        _ => schema.or_else(|| self.database.clone())?,
                    };
                    Some((schema, table))
                })
                .collect(),
        )
    }

    /// MariaDB: what a statement says of the result columns its wire
    /// doesn't place ([`crate::vectors::SelectNames`]), read only when a
    /// result column needs it.
    fn statement_names<'s>(&self, sql: &'s str) -> Option<StatementNames<'s>> {
        (self.variant.base() == Variant::MariaDb).then(|| StatementNames {
            sql,
            current: self.database.clone(),
            parsed: std::sync::OnceLock::new(),
        })
    }

    /// Before a run whose rows go to a sink (an export), which keeps none
    /// to settle later: the vector columns of what it reads, looked up.
    async fn look_up_before(&mut self, sql: &str) {
        if !crate::vectors::looked_up(self.variant) {
            return;
        }
        if let Some(from) = self.query_tables(sql) {
            let stale: Vec<(String, String)> = from
                .into_iter()
                .filter(|(s, t)| !self.vector_columns.table_fresh(s, t))
                .collect();
            self.look_up_tables(&stale).await;
            return;
        }
        let current = match self.database.clone() {
            Some(db) => Some(db),
            None => self.current_database().await,
        };
        // The schemas its tables name, else the current one.
        let schemas: std::collections::BTreeSet<String> = match crate::vectors::from_tables(sql) {
            Some(list) => list
                .into_iter()
                .filter_map(|(schema, _)| schema.or_else(|| current.clone()))
                .collect(),
            None => current.iter().cloned().collect(),
        };
        for schema in schemas {
            if !self.vector_columns.fresh(&schema) {
                self.look_up_vectors(&schema).await;
            }
        }
        // MariaDB's derived tables: their columns are looked up in the
        // tables the statement names.
        if let Some(names) = self.statement_names(sql).filter(|n| n.get().has_derived()) {
            let stale: Vec<(String, String)> = names
                .get()
                .tables_in(current.as_deref())
                .into_iter()
                .filter(|(s, t)| !self.vector_columns.table_fresh(s, t))
                .collect();
            self.look_up_tables(&stale).await;
        }
    }

    /// The warnings of a run: SHOW WARNINGS lists the last statement's
    /// (their text for it), the count for earlier statements of a
    /// multi-statement text.
    async fn report_warnings(&mut self, mut warned: Vec<u16>, out: &mut QueryOutcome) {
        let last = warned.pop().unwrap_or(0);
        for n in warned {
            if let Some(note) = warnings_note(n) {
                out.warning(note);
            }
        }
        if last > 0 {
            match self.show_warnings().await {
                Some(list) if !list.is_empty() => {
                    for m in list {
                        out.message(m);
                    }
                }
                _ => out.warning(warnings_note(last).unwrap_or_default()),
            }
        }
    }

    /// Whether this server runs protected reads (see `read_only.rs`).
    async fn protected_reads(&mut self) -> bool {
        if let Some(yes) = self.protected_reads {
            return yes;
        }
        let yes = match self.variant {
            Variant::MySql | Variant::MariaDb => match self.rows("SELECT VERSION()").await {
                Ok(rows) => {
                    let text = rows.first().and_then(|r| at(r, 0)).unwrap_or_default();
                    crate::read_only::supported(self.variant, self.conn.server_version(), &text)
                }
                // Not cached: the connection may come back.
                Err(_) => return false,
            },
            _ => false,
        };
        self.protected_reads = Some(yes);
        yes
    }

    /// The session's transaction access mode: READ ONLY?
    async fn session_read_only(&mut self) -> Result<bool> {
        // `transaction_read_only` since MySQL 5.7.20 / MariaDB 11.1, before
        // that `tx_read_only`.
        let rows = match self.rows("SELECT @@session.transaction_read_only").await {
            Ok(rows) => rows,
            Err(_) => self.rows("SELECT @@session.tx_read_only").await?,
        };
        Ok(rows
            .first()
            .and_then(|r| at(r, 0))
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("on")))
    }

    /// A protected read dropped half-way (a timeout): the connection may
    /// be mid-reply, out of step with the next command, so it's replaced
    /// (the old one is killed; the server rolls its transaction back).
    async fn settle_dropped_read(&mut self) -> Result<()> {
        let Some(was_read_only) = self.read_only_pending else {
            return Ok(());
        };
        let old = self.conn.id();
        self.reconnect(was_read_only).await?;
        if let Err(e) = self.conn.query_drop(format!("KILL {old}")).await {
            tracing::debug!("mysql: killing a dropped read's connection: {e}");
        }
        self.read_only_pending = None;
        Ok(())
    }

    /// Ends a protected read: rolls its transaction back and gives the
    /// session its access mode back; a connection that can't is replaced
    /// (the server rolls back the transaction of a closed one).
    async fn settle_read_only(&mut self) -> Result<()> {
        let Some(was_read_only) = self.read_only_pending else {
            return Ok(());
        };
        // The mode is set back either way: what ran may have changed it.
        let mode = if was_read_only {
            "SET SESSION TRANSACTION READ ONLY"
        } else {
            "SET SESSION TRANSACTION READ WRITE"
        };
        let done = self.conn.query_drop("ROLLBACK").await.is_ok()
            && self.conn.query_drop(mode).await.is_ok();
        if !done {
            self.reconnect(was_read_only).await?;
        }
        self.read_only_pending = None;
        Ok(())
    }

    /// A new connection in place of this one, with its database, charset
    /// and access mode. Not for a session with an "on connect" setup: that
    /// one fails with a connection error, so the app replaces it and runs
    /// the setup again.
    async fn reconnect(&mut self, read_only: bool) -> Result<()> {
        if self.setup {
            return Err(Error::Connect(
                "Se cortó la conexión con el servidor. La sesión tenía una configuración al conectar: se abre una nueva que la vuelve a aplicar. Volvé a ejecutar.".into(),
            ));
        }
        self.opts = fresh_opts(&self.opts, self.relogin.as_deref()).await?;
        let conn = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            Conn::new(self.opts.clone()),
        )
        .await
        .map_err(|_| Error::Connect("tiempo de espera agotado".into()))?
        .map_err(err)?;
        // Dropping the old one closes it.
        drop(std::mem::replace(&mut self.conn, conn));
        self.conn_id.store(self.conn.id(), Ordering::SeqCst);
        let mut setup = vec!["SET NAMES utf8mb4".to_string()];
        if let Some(db) = self
            .database
            .as_deref()
            .filter(|_| !self.variant.single_namespace())
        {
            setup.push(format!(
                "USE {}",
                quote_ident(dbine_driver::sql::Quote::Backtick, db)
            ));
        }
        if read_only {
            setup.push("SET SESSION TRANSACTION READ ONLY".into());
        }
        for s in setup {
            self.conn.query_drop(s).await.map_err(err)?;
        }
        // A new connection starts with the server's sql_mode.
        self.read_string_modes().await;
        Ok(())
    }

    /// `statement` with only the server's protection: no text checks
    /// (`read_only::refusal`), always rolled back and the session's access
    /// mode given back.
    pub(crate) async fn server_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let was_read_only = self.session_read_only().await?;
        self.read_only_pending = Some(was_read_only);
        let res = self
            .read_in_read_only_transaction(statement, max_rows, out)
            .await;
        let settled = self.settle_read_only().await;
        res.and(settled)
    }

    /// `statement` as a prepared statement (exactly one statement) inside
    /// a read-only transaction, with the session's access mode READ ONLY
    /// too, so a DDL's implicit commit or a COMMIT only opens another
    /// read-only transaction. The caller rolls back (`settle_read_only`).
    async fn read_in_read_only_transaction(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.conn
            .query_drop("SET SESSION TRANSACTION READ ONLY")
            .await
            .map_err(err)?;
        self.conn
            .query_drop("START TRANSACTION READ ONLY")
            .await
            .map_err(err)?;
        // The server says so in the OK packet; an emulation that accepts
        // the words and ignores them doesn't.
        let flags = self.conn.last_ok_packet().map(|ok| ok.status_flags());
        if !flags.is_some_and(|f| {
            f.contains(StatusFlags::SERVER_STATUS_IN_TRANS)
                && f.contains(StatusFlags::SERVER_STATUS_IN_TRANS_READONLY)
        }) {
            self.protected_reads = Some(false);
            return Err(Error::Unsupported(
                "el servidor no confirmó la transacción de solo lectura".into(),
            ));
        }
        let stmt = self
            .conn
            .prep(statement)
            .await
            .map_err(|e| stmt_err(statement, e))?;
        let from = self.query_tables(statement);
        let names = self.statement_names(statement);
        let hints = VectorHints::new(&self.vector_columns, self.variant, from, names);
        let read = match self.conn.exec_iter(&stmt, ()).await {
            Ok(result) => {
                read_results(result, statement, max_rows, out, &hints, &mut Vec::new()).await
            }
            Err(e) => Err(stmt_err(statement, e)),
        };
        // Out of mysql_async's statement cache: AI reads aren't reused.
        if let Err(e) = self.conn.close(stmt).await {
            tracing::debug!("mysql: closing a prepared statement: {e}");
        }
        let (warned, pending) = read?;
        // Before the rollback, which clears them.
        self.report_warnings(warned, out).await;
        self.settle_vectors(out, pending).await;
        Ok(())
    }
}

/// Where a result column's vectors are looked up.
#[derive(Debug, Clone)]
pub(crate) enum Place {
    /// The catalog column it comes from (the wire names it).
    Column {
        schema: String,
        table: String,
        column: String,
    },
    /// A column of that name in the tables the query reads (GreptimeDB,
    /// Manticore: the wire doesn't name its table).
    Query {
        tables: Vec<(String, String)>,
        column: String,
    },
}

/// A result column the catalog may say holds vectors, whose schema the
/// session hadn't looked up when its rows came: settled after the run
/// ([`MySqlSession::settle_vectors`]).
pub(crate) struct PendingVector {
    result: usize,
    col: usize,
    place: Place,
    /// Binary cells, kept as they came (`row`, bytes) and shown as `null`
    /// until settled: hex cut at 1 KiB can't be read back as a vector.
    raw: Vec<(usize, Vec<u8>)>,
    binary: bool,
}

/// What `read_results` knows about vector columns before the rows come.
pub(crate) struct VectorHints<'a> {
    seen: &'a crate::vectors::SeenColumns,
    /// The engine's vectors are found through the catalog.
    lookup: bool,
    variant: Variant,
    /// The (schema, table)s the query reads, for the engines whose result
    /// columns don't say their table (GreptimeDB, Manticore).
    from: Option<Vec<(String, String)>>,
    /// MariaDB: what the statement says of the columns its wire doesn't
    /// place (aliased expressions, derived tables).
    names: Option<StatementNames<'a>>,
}

/// A MariaDB statement's [`crate::vectors::SelectNames`], read the first
/// time a result column needs them (a statement without a binary string
/// column, such as an INSERT script, is never read), and the session's
/// database for its unqualified tables.
pub(crate) struct StatementNames<'a> {
    sql: &'a str,
    current: Option<String>,
    parsed: std::sync::OnceLock<crate::vectors::SelectNames>,
}

impl StatementNames<'_> {
    fn get(&self) -> &crate::vectors::SelectNames {
        self.parsed
            .get_or_init(|| crate::vectors::SelectNames::of(self.sql))
    }
}

impl<'a> VectorHints<'a> {
    /// What `read_results` knows of a statement's vector columns before it
    /// runs: what the session saw, and the tables it reads (`from`).
    fn new(
        seen: &'a crate::vectors::SeenColumns,
        variant: Variant,
        from: Option<Vec<(String, String)>>,
        names: Option<StatementNames<'a>>,
    ) -> Self {
        VectorHints {
            seen,
            lookup: crate::vectors::looked_up(variant),
            variant,
            from,
            names,
        }
    }

    /// A column the wire names by a derived table: where it's looked up.
    /// Only a binary string can be a MariaDB vector.
    fn derived(&self, c: &mysql_async::Column) -> Option<Place> {
        let names = self.names.as_ref()?;
        if c.org_table_str().is_empty() || !is_binary(c) || !may_be_vector(c) {
            return None;
        }
        let (tables, column) = names.get().derived_place(
            &c.schema_str(),
            &c.org_table_str(),
            &c.org_name_str(),
            names.current.as_deref(),
        )?;
        Some(Place::Query { tables, column })
    }

    /// A column with no table made by `VEC_FromText(…) AS x`.
    fn named_vector(&self, c: &mysql_async::Column) -> Option<dbine_driver::VectorMeta> {
        let names = self.names.as_ref()?;
        names.get().names_vector(&c.name_str(), &c.org_name_str())
    }

    fn variant(&self) -> Variant {
        self.variant
    }

    /// What the session knows of a result column.
    fn known(&self, place: &Place) -> crate::vectors::Known {
        match place {
            Place::Column {
                schema,
                table,
                column,
            } => self.seen.known_at(self.variant, schema, table, column),
            Place::Query { tables, column } => self.seen.known_in(self.variant, tables, column),
        }
    }
}

/// The result sets of a run into `out` (text or binary protocol): rows,
/// affected counts, info. Returns each set's warning count, in order, and
/// the columns whose vectors are settled after the run. `sets` gets, per
/// set read to its end, whether it had columns (even when a later one fails).
async fn read_results<P: mysql_async::prelude::Protocol>(
    mut result: QueryResult<'_, 'static, P>,
    sql: &str,
    max_rows: usize,
    out: &mut QueryOutcome,
    hints: &VectorHints<'_>,
    sets: &mut Vec<bool>,
) -> Result<(Vec<u16>, Vec<PendingVector>)> {
    use crate::vectors::Known;
    {
        // Warning counts of the result sets, in order.
        let mut warned: Vec<u16> = Vec::new();
        let mut pending: Vec<PendingVector> = Vec::new();
        // Rows go to a sink (an export) instead of `out`: nothing to settle later.
        let kept = out.sink.is_none();
        // One pass per result set; `next` returns None at each set's end
        // and moves on to the following one.
        while let Some(cols) = result.columns() {
            // Per column: the vector it holds, when known.
            let mut vectors: Vec<Option<dbine_driver::VectorMeta>> = vec![None; cols.len()];
            let first_pending = pending.len();
            if cols.is_empty() {
                out.push_affected(result.affected_rows());
                // "Records: 3  Duplicates: 0  Warnings: 0", "Rows matched: …".
                let info = result.info();
                if !info.trim().is_empty() {
                    out.info(info.trim().to_string());
                }
                if let Some(id) = result.last_insert_id().filter(|&id| id > 0) {
                    out.info(format!("Último id generado: {id}"));
                }
            } else {
                let index = out.results.len();
                let mut header = Vec::with_capacity(cols.len());
                for (i, c) in cols.iter().enumerate() {
                    let mut rc = result_column(c);
                    // MariaDB's derived tables first: a merged one's columns
                    // name the derived table as their table.
                    let place = if let Some(p) = hints.derived(c) {
                        Some(p)
                    } else if !c.org_table_str().is_empty() && !c.schema_str().is_empty() {
                        Some(Place::Column {
                            schema: c.schema_str().into_owned(),
                            table: c.org_table_str().into_owned(),
                            column: c.org_name_str().into_owned(),
                        })
                    } else {
                        hints.from.as_ref().map(|tables| {
                            let name = if c.org_name_str().is_empty() {
                                c.name_str()
                            } else {
                                c.org_name_str()
                            };
                            Place::Query {
                                tables: tables.clone(),
                                column: name.into_owned(),
                            }
                        })
                    };
                    // MariaDB's VEC_FromText(…) column: an expression, no
                    // table (named after it, or by its alias).
                    if let (None, true, None) = (&rc.vector, is_binary(c), &place) {
                        if let Some(m) =
                            crate::vectors::expression_vector(hints.variant(), &c.name_str())
                                .or_else(|| hints.named_vector(c))
                        {
                            rc = rc.with_vector(m);
                            rc.type_name = "vector".into();
                        }
                    }
                    if let (None, true, true, Some(place)) =
                        (&rc.vector, hints.lookup, may_be_vector(c), place)
                    {
                        match hints.known(&place) {
                            Known::Vector(ty) => {
                                if let Some(m) = crate::vectors::meta(hints.variant(), &ty) {
                                    rc = rc.with_vector(m);
                                    rc.type_name = crate::vectors::type_name(&ty);
                                }
                            }
                            Known::NotVector => {}
                            Known::Unknown if kept => pending.push(PendingVector {
                                result: index,
                                col: i,
                                place,
                                raw: Vec::new(),
                                binary: is_binary(c),
                            }),
                            Known::Unknown => {}
                        }
                    }
                    vectors[i] = rc.vector.clone();
                    header.push(rc);
                }
                out.begin_result(header);
            }
            loop {
                let row = match result.next().await {
                    Ok(Some(row)) => row,
                    Ok(None) => break,
                    Err(e) => {
                        // What came is still shown: binary cells as bytes.
                        settle_unknown(out, pending, |_| None);
                        return Err(stmt_err(sql, e));
                    }
                };
                if !out.wants_row(max_rows) {
                    // Past the cap a row is only counted, never converted.
                    // Under `sql_select_limit` (an interactive read) only
                    // one comes, and it marks the total as not exact; any
                    // other result is read on and counted whole.
                    out.count_row();
                    continue;
                }
                let cols = row.columns();
                let at = out.results.last().map_or(0, |r| r.rows.len());
                let stored = kept && at < max_rows;
                let mut cells: Vec<serde_json::Value> = Vec::with_capacity(cols.len());
                for (i, (c, v)) in cols.iter().zip(row.unwrap()).enumerate() {
                    if let Some(m) = &vectors[i] {
                        cells.push(vector_cell(m, c, v));
                        continue;
                    }
                    let p = pending[first_pending..].iter_mut().find(|p| p.col == i);
                    match (p, v) {
                        (Some(p), mysql_async::Value::Bytes(b)) if p.binary && stored => {
                            p.raw.push((at, b));
                            cells.push(serde_json::Value::Null);
                        }
                        (_, v) => cells.push(cell(c, v)),
                    }
                }
                out.push_row(cells, max_rows);
            }
            warned.push(result.warnings());
            sets.push(!cols.is_empty());
        }
        // `columns()` reads an error in a later statement as "no more
        // results"; this surfaces it (and clears it from the connection).
        let done = result.drop_result().await.map_err(|e| stmt_err(sql, e));
        if let Err(e) = done {
            // What came is still shown: binary cells as bytes.
            settle_unknown(out, pending, |_| None);
            return Err(e);
        }
        Ok((warned, pending))
    }
}

/// The pending vector columns of a run settled with `kind_of` (where the
/// column comes from → catalog type when it's a vector): headers marked and
/// cells written whole; the rest's binary cells shown as bytes.
fn settle_unknown(
    out: &mut QueryOutcome,
    pending: Vec<PendingVector>,
    kind_of: impl Fn(&Place) -> Option<(String, dbine_driver::VectorMeta)>,
) {
    for p in pending {
        let Some(r) = out.results.get_mut(p.result) else {
            continue;
        };
        let found = kind_of(&p.place);
        if let (Some((ty, meta)), Some(col)) = (&found, r.columns.get_mut(p.col)) {
            col.type_name = crate::vectors::type_name(ty);
            col.vector = Some(meta.clone());
        }
        for (row, b) in p.raw {
            let text = found
                .as_ref()
                .and_then(|(_, m)| crate::vectors::cell(m, &b, true));
            if let Some(c) = r.rows.get_mut(row).and_then(|r| r.get_mut(p.col)) {
                *c = text.map_or_else(|| dbine_driver::json_bytes(&b), serde_json::Value::String);
            }
        }
        if let (Some((_, meta)), false) = (&found, p.binary) {
            for row in &mut r.rows {
                if let Some(serde_json::Value::String(s)) = row.get_mut(p.col) {
                    if let Some(t) = crate::vectors::cell(meta, s.as_bytes(), false) {
                        *s = t;
                    }
                }
            }
        }
    }
}

impl MySqlSession {
    /// `SHOW WARNINGS` as messages (Note as info); `None` when the engine
    /// refuses it.
    async fn show_warnings(&mut self) -> Option<Vec<Message>> {
        let rows = match self.rows("SHOW WARNINGS").await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::debug!("{:?}: SHOW WARNINGS: {e}", self.variant);
                return None;
            }
        };
        Some(
            rows.iter()
                .filter_map(|r| {
                    let text = named(r, &["Message"]).or_else(|| at(r, 2))?;
                    let level = named(r, &["Level"])
                        .or_else(|| at(r, 0))
                        .unwrap_or_default();
                    let level = if level.eq_ignore_ascii_case("note") {
                        MessageLevel::Info
                    } else {
                        MessageLevel::Warning
                    };
                    let code = named(r, &["Code"])
                        .or_else(|| at(r, 1))
                        .filter(|c| !c.is_empty() && c != "0");
                    Some(Message {
                        level,
                        text,
                        code,
                        ..Default::default()
                    })
                })
                .collect(),
        )
    }

    /// `sql`'s statements, or `sql` itself when no word `use` is in it
    /// (no need to split: only USE is looked for).
    async fn statements_of(&mut self, sql: &str) -> Vec<String> {
        if sql.to_ascii_lowercase().contains("use") {
            self.statements(sql).await
        } else {
            Vec::new()
        }
    }

    /// Statements of `sql` as the mysql CLI sends them (DELIMITER applied,
    /// client commands left out), read as the session's `sql_mode` says.
    async fn statements(&mut self, sql: &str) -> Vec<String> {
        self.units(sql).await.into_iter().map(|u| u.text).collect()
    }

    /// [`Self::statements`] with where each one is in `sql`.
    async fn units(&mut self, sql: &str) -> Vec<ScriptStatement> {
        let d = self.dialect().await;
        server_units(sql, &d)
    }
}

/// The statements of `sql` the server gets, with where each one is.
fn server_units(sql: &str, d: &dbine_driver::ScriptDialect) -> Vec<ScriptStatement> {
    dbine_driver::sql::split_script(sql, d)
        .into_iter()
        .filter(|u| u.kind != StatementKind::ClientCommand)
        .collect()
}

/// An error of one statement of `sql` (relative to its text), moved to
/// where that statement is in `sql`.
fn moved_error(mut se: ScriptError, unit: &ScriptStatement) -> ScriptError {
    let inner = se.offset.unwrap_or(0).min(unit.text.len());
    se.offset = Some(unit.start + inner);
    se.line = Some(unit.line + se.line.map_or(0, |l| l.saturating_sub(1)));
    se
}

/// An error of `sql` sent whole, placed on the statement that failed.
/// Each statement answers one result set, but a `CALL` answers one per
/// result its procedure returns and then its status (no columns): `sets`
/// (per set the run finished, whether it had columns) says how many
/// statements ran, so the next one failed. A syntax error's position is
/// looked for in that statement (the server counts its lines from there).
/// One statement, or more sets than statements: the error as it was.
fn place_error(
    sql: &str,
    d: &dbine_driver::ScriptDialect,
    sets: &[bool],
    se: ScriptError,
) -> ScriptError {
    let units = server_units(sql, d);
    if units.len() < 2 {
        return se;
    }
    let Some(i) = failed_unit(&units, d, sets) else {
        return se;
    };
    let unit = &units[i];
    let (offset, line) = if crate::is_syntax(&se) {
        crate::error_position(&unit.text, &se.message)
    } else {
        (None, None)
    };
    let se = ScriptError { offset, line, ..se };
    moved_error(se, unit)
}

/// The unit of `units` that was running when the run stopped, from the
/// result sets it finished (see [`place_error`]).
fn failed_unit(
    units: &[ScriptStatement],
    d: &dbine_driver::ScriptDialect,
    sets: &[bool],
) -> Option<usize> {
    let mut sets = sets.iter();
    for (i, unit) in units.iter().enumerate() {
        let call = leading_keyword(&unit.text, d).as_deref() == Some("call");
        loop {
            match sets.next() {
                None => return Some(i),
                // A procedure's result: its CALL goes on.
                Some(true) if call => {}
                Some(_) => break,
            }
        }
    }
    None
}

/// A parameter as mysql_async sends it: integers as integers (`LIMIT ?`
/// takes no text), other numbers as their text (exact; the server
/// converts), dates as DATE / DATETIME values.
fn bind_value(v: &ParamValue) -> mysql_async::Value {
    use mysql_async::Value as V;
    let date = |d: &str| -> (u16, u8, u8) {
        (
            d[0..4].parse().unwrap_or(0),
            d[5..7].parse().unwrap_or(0),
            d[8..10].parse().unwrap_or(0),
        )
    };
    match v {
        ParamValue::Null => V::NULL,
        ParamValue::Text(s) => V::Bytes(s.as_bytes().to_vec()),
        ParamValue::Number(n) => n
            .parse::<i64>()
            .map(V::Int)
            .unwrap_or_else(|_| V::Bytes(n.as_bytes().to_vec())),
        ParamValue::Bool(b) => V::Int(*b as i64),
        ParamValue::Date(d) => {
            let (y, m, dd) = date(d);
            V::Date(y, m, dd, 0, 0, 0, 0)
        }
        ParamValue::DateTime(dt) => {
            let (y, m, dd) = date(dt);
            let t = &dt[11..];
            let (h, mi, sec) = (
                t[0..2].parse().unwrap_or(0),
                t[3..5].parse().unwrap_or(0),
                t[6..8].parse().unwrap_or(0),
            );
            let micro = t
                .get(9..)
                .map(|f| format!("{f:0<6}")[..6].parse().unwrap_or(0))
                .unwrap_or(0);
            V::Date(y, m, dd, h, mi, sec, micro)
        }
    }
}

/// Whether a column type takes unquoted numeric defaults.
fn numeric_type(ty: &str) -> bool {
    let base = ty.trim().to_ascii_lowercase();
    let base = base.split(['(', ' ']).next().unwrap_or("");
    [
        "tinyint",
        "smallint",
        "mediumint",
        "int",
        "integer",
        "bigint",
        "largeint",
        "decimal",
        "numeric",
        "float",
        "double",
        "real",
        "year",
        "boolean",
        "bool",
        "int8",
        "int16",
        "int32",
        "int64",
        "uint8",
        "uint16",
        "uint32",
        "uint64",
        "float32",
        "float64",
    ]
    .contains(&base)
}

fn is_now(d: &str) -> bool {
    let l = d.to_ascii_lowercase();
    l.starts_with("current_timestamp") || l.starts_with("now(") || l.starts_with("localtimestamp")
}

/// `information_schema.COLUMNS.COLUMN_DEFAULT` as a DEFAULT clause body.
/// MariaDB already gives an SQL expression (`'x'`, `NULL`, `current_timestamp()`);
/// MySQL gives the bare literal, and expressions (EXTRA `DEFAULT_GENERATED`)
/// without their parentheses. `ON UPDATE` from EXTRA rides along.
pub(crate) fn column_default(
    raw: Option<&str>,
    extra: &str,
    ty: &str,
    maria: bool,
) -> Option<String> {
    let extra_l = extra.to_ascii_lowercase();
    let d = raw.and_then(|d| {
        if maria {
            return (!d.eq_ignore_ascii_case("NULL")).then(|| d.to_string());
        }
        Some(if is_now(d) {
            d.to_string()
        } else if extra_l.contains("default_generated") {
            // MySQL shows the expression's quotes escaped: concat(_utf8mb4\'a\').
            format!("({})", d.replace("\\'", "'"))
        } else if (d.starts_with("b'") && ty.starts_with("bit")) || numeric_type(ty) {
            d.to_string()
        } else if d.ends_with(')')
            && d.contains('(')
            && !d.contains(' ')
            && !ty.contains("char")
            && !ty.contains("text")
        {
            // Function defaults of the emulations (GreptimeDB's current_timestamp()…).
            d.to_string()
        } else {
            lit(d)
        })
    });
    match extra_l.find("on update ") {
        Some(i) => Some(format!(
            "{} ON UPDATE {}",
            d.as_deref().unwrap_or("NULL"),
            extra[i + "on update ".len()..].trim()
        )),
        None => d,
    }
}

/// Manticore's statements: split by the lexer (backslash escapes, `;`
/// inside comments), comments taken out.
fn manticore_statements(sql: &str) -> Vec<String> {
    let d = crate::script_dialect(Variant::Manticore);
    dbine_driver::sql::split_script(sql, &d)
        .into_iter()
        .map(|u| {
            dbine_driver::sql::strip_comments(&u.text, &d, false)
                .trim()
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// How long a StarRocks / Doris schema change waits for the table's running one.
const OLAP_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// One schema-change statement (safe to send again: it failed as a whole).
fn olap_schema_change(sql: &str) -> bool {
    // The notes the DDL says before a statement (`-- …` lines) aside.
    let body: Vec<&str> = sql
        .trim()
        .lines()
        .skip_while(|l| l.trim_start().starts_with("--"))
        .collect();
    let body = body.join("\n");
    let s = body.trim().trim_end_matches(';').trim();
    let u = s.to_ascii_uppercase();
    !s.contains(';')
        && (u.starts_with("ALTER TABLE")
            || u.starts_with("CREATE INDEX")
            || u.starts_with("DROP INDEX"))
}

/// StarRocks' and Doris' "the table is busy with another schema change".
fn olap_busy(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("schema change operation is in progress")
        || m.contains("is not normal")
        || m.contains("do not allow doing alter ops")
}

fn fk_rule(r: Option<String>) -> Option<String> {
    r.filter(|r| !r.eq_ignore_ascii_case("NO ACTION") && !r.eq_ignore_ascii_case("RESTRICT"))
}

impl MySqlSession {
    /// Every table from information_schema: one query per catalog view.
    async fn catalog_schema(&mut self) -> Result<Vec<TableSchema>> {
        let v = self.variant;
        let Some(db) = self.current_database().await else {
            return Ok(Vec::new());
        };
        let dbl = lit(&db);
        let maria = v == Variant::MariaDb
            || (v == Variant::MySql
                && self
                    .server_version()
                    .await
                    .unwrap_or_default()
                    .contains("MariaDB"));
        let olap = matches!(v, Variant::StarRocks | Variant::Doris);

        let mut tables: BTreeMap<String, TableSchema> = BTreeMap::new();
        for r in self
            .rows(&format!(
                "SELECT * FROM information_schema.TABLES WHERE TABLE_SCHEMA = {dbl}"
            ))
            .await?
        {
            let Some(name) = named(&r, &["TABLE_NAME"]) else {
                continue;
            };
            if table_kind(&named(&r, &["TABLE_TYPE"]).unwrap_or_default()) != Some(kinds::TABLE) {
                continue;
            }
            let mut t = TableSchema {
                kind: kinds::TABLE.into(),
                name: name.clone(),
                comment: named(&r, &["TABLE_COMMENT"]).filter(|c| !c.is_empty()),
                ..Default::default()
            };
            if v.is_mysql_server() {
                if let Some(e) = named(&r, &["ENGINE"]) {
                    t.options.insert("engine".into(), e);
                }
            }
            if matches!(
                v,
                Variant::MySql | Variant::MariaDb | Variant::TiDb | Variant::OceanBase
            ) {
                if let Some(c) = named(&r, &["TABLE_COLLATION"]).filter(|c| !c.is_empty()) {
                    t.options.insert(
                        "charset".into(),
                        c.split('_').next().unwrap_or_default().to_string(),
                    );
                    t.options.insert("collation".into(), c);
                }
            }
            if v == Variant::TiDb {
                // Kept only for tables with a primary key (below).
                if let Some(pk) = named(&r, &["TIDB_PK_TYPE"]).filter(|p| !p.is_empty()) {
                    t.options
                        .insert("clustered_index".into(), pk.to_ascii_uppercase());
                }
            }
            tables.insert(name, t);
        }

        // Columns, plus key columns by COLUMN_KEY for engines without
        // KEY_COLUMN_USAGE.
        let mut cols: Vec<(String, u64, ColumnDef, String)> = Vec::new();
        for r in self
            .rows(&format!(
                "SELECT * FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = {dbl}"
            ))
            .await?
        {
            let (Some(table), Some(name)) =
                (named(&r, &["TABLE_NAME"]), named(&r, &["COLUMN_NAME"]))
            else {
                continue;
            };
            if !tables.contains_key(&table) {
                continue;
            }
            let extra = named(&r, &["EXTRA"]).unwrap_or_default();
            let mut ty = named(&r, &["COLUMN_TYPE"])
                .filter(|t| !t.is_empty())
                .or_else(|| named(&r, &["DATA_TYPE"]))
                .unwrap_or_default();
            // `enum('a','b')` / `set('r','w')`, before a suffix is added.
            let enum_values = dbine_driver::enum_values_of_type(&ty);
            if v == Variant::MySql && !maria {
                // A spatial column's SRID (MySQL 8), which its spatial index needs.
                if let Some(srid) = named(&r, &["SRS_ID"]).filter(|s| !s.is_empty()) {
                    ty = format!("{ty} SRID {srid}");
                }
            }
            let generated = named(&r, &["GENERATION_EXPRESSION"]).filter(|g| !g.is_empty());
            let extra_l = extra.to_ascii_lowercase();
            let raw_default = named(&r, &["COLUMN_DEFAULT"]);
            let mut default_value = column_default(
                raw_default.as_deref(),
                &extra,
                &ty.to_ascii_lowercase(),
                maria,
            );
            if let Some(g) = generated
                .filter(|_| extra_l.contains("generated") && !extra_l.contains("default_generated"))
            {
                let kind = if extra_l.contains("stored") || extra_l.contains("persistent") {
                    "STORED"
                } else {
                    "VIRTUAL"
                };
                ty = format!("{ty} GENERATED ALWAYS AS ({g}) {kind}");
                default_value = None;
            }
            let ord = named(&r, &["ORDINAL_POSITION"])
                .and_then(|o| o.parse().ok())
                .unwrap_or(0);
            let key = named(&r, &["COLUMN_KEY"])
                .unwrap_or_default()
                .to_ascii_uppercase();
            let def = ColumnDef {
                name,
                data_type: ty,
                nullable: named(&r, &["IS_NULLABLE"]).is_none_or(|n| n.eq_ignore_ascii_case("YES")),
                default_value,
                auto_increment: extra_l.contains("auto_increment"),
                comment: named(&r, &["COLUMN_COMMENT"]).filter(|c| !c.is_empty()),
                enum_values,
                ..Default::default()
            };
            cols.push((table, ord, def, key));
        }
        cols.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        let mut col_pk: HashMap<String, Vec<String>> = HashMap::new();
        for (table, _, def, key) in cols {
            let t = tables.get_mut(&table).expect("filtered above");
            match key.as_str() {
                "TIME INDEX" => {
                    t.options.insert("time_index".into(), def.name.clone());
                }
                "PRI" | "UNI" if olap => {
                    t.primary_key
                        .get_or_insert_with(Default::default)
                        .columns
                        .push(def.name.clone());
                    if key == "UNI" {
                        t.options.insert("key_model".into(), "unique".into());
                    }
                }
                "PRI" => col_pk
                    .entry(table.clone())
                    .or_default()
                    .push(def.name.clone()),
                "DUP" | "AGG" if olap => {
                    // An AGGREGATE KEY table says so: its vector indexes
                    // can't be built (see `design::olap_model`).
                    let model = if key == "AGG" {
                        "aggregate"
                    } else {
                        "duplicate"
                    };
                    t.options.insert("key_model".into(), model.into());
                    let k = t.options.entry("key_columns".into()).or_default();
                    k.push_str(&format!(
                        "{}{}",
                        if k.is_empty() { "" } else { ", " },
                        def.name
                    ));
                }
                _ => {}
            }
            t.columns.push(def);
        }

        if !olap {
            // Primary keys and foreign keys, columns in key order.
            let mut kcu = self
                .optional_rows(&format!(
                    "SELECT * FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = {dbl}"
                ))
                .await;
            let pos = |r: &Row| {
                named(r, &["ORDINAL_POSITION"])
                    .and_then(|o| o.parse::<u64>().ok())
                    .unwrap_or(0)
            };
            kcu.sort_by_key(pos);
            let mut rules: HashMap<(String, String), (Option<String>, Option<String>)> =
                HashMap::new();
            if v.has_foreign_keys() {
                let sql = format!("SELECT * FROM information_schema.REFERENTIAL_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = {dbl}");
                for r in self.optional_rows(&sql).await {
                    if let (Some(t), Some(c)) =
                        (named(&r, &["TABLE_NAME"]), named(&r, &["CONSTRAINT_NAME"]))
                    {
                        rules.insert(
                            (t, c),
                            (
                                fk_rule(named(&r, &["DELETE_RULE"])),
                                fk_rule(named(&r, &["UPDATE_RULE"])),
                            ),
                        );
                    }
                }
            }
            let mut fks: BTreeMap<(String, String), ForeignKeyDef> = BTreeMap::new();
            let mut pks: HashMap<String, Vec<String>> = HashMap::new();
            for r in &kcu {
                let (Some(table), Some(cname), Some(col)) = (
                    named(r, &["TABLE_NAME"]),
                    named(r, &["CONSTRAINT_NAME"]),
                    named(r, &["COLUMN_NAME"]),
                ) else {
                    continue;
                };
                if cname == "PRIMARY" {
                    pks.entry(table).or_default().push(col);
                } else if let Some(ref_table) =
                    named(r, &["REFERENCED_TABLE_NAME"]).filter(|_| v.has_foreign_keys())
                {
                    let (on_delete, on_update) = rules
                        .get(&(table.clone(), cname.clone()))
                        .cloned()
                        .unwrap_or_default();
                    let fk = fks
                        .entry((table, cname.clone()))
                        .or_insert_with(|| ForeignKeyDef {
                            name: Some(cname),
                            ref_schema: named(r, &["REFERENCED_TABLE_SCHEMA"]).filter(|s| *s != db),
                            ref_table,
                            on_delete,
                            on_update,
                            ..Default::default()
                        });
                    fk.columns.push(col);
                    fk.ref_columns
                        .push(named(r, &["REFERENCED_COLUMN_NAME"]).unwrap_or_default());
                }
            }
            for (name, t) in tables.iter_mut() {
                // Engines without KEY_COLUMN_USAGE: COLUMN_KEY, in column order.
                let pk = pks
                    .remove(name)
                    .or_else(|| col_pk.remove(name))
                    .unwrap_or_default();
                if !pk.is_empty() {
                    t.primary_key = Some(KeyDef {
                        name: None,
                        columns: pk,
                    });
                }
            }
            for ((table, _), fk) in fks {
                if let Some(t) = tables.get_mut(&table) {
                    t.foreign_keys.push(fk);
                }
            }
        }

        if v != Variant::Databend {
            self.catalog_indexes(&dbl, &mut tables).await;
        } else {
            // Inverted, ngram and aggregating indexes.
            for r in self.optional_rows("SELECT * FROM system.indexes").await {
                let s = |n: &str| named(&r, &[n]).unwrap_or_default();
                if let Some((table, ix)) = crate::structure::databend_index(
                    &db,
                    &s("name"),
                    &s("type"),
                    &s("original"),
                    &s("definition"),
                ) {
                    if let Some(t) = tables.get_mut(&table) {
                        t.indexes.push(ix);
                    }
                }
            }
            for t in tables.values_mut() {
                t.indexes.sort_by(|a, b| a.name.cmp(&b.name));
            }
        }
        if v.has_checks() {
            self.catalog_checks(&dbl, &mut tables).await;
        }
        self.show_create_details(&mut tables).await;
        for t in tables.values_mut() {
            if t.primary_key.is_none() {
                t.options.remove("clustered_index");
            }
        }
        Ok(tables.into_values().collect())
    }

    /// Indexes and unique constraints, with what makes two of them
    /// different: key prefixes, expressions (functional indexes), DESC
    /// parts, INVISIBLE / IGNORED, comments; StarRocks / Doris index types
    /// and their properties; GreptimeDB's column indexes.
    async fn catalog_indexes(&mut self, dbl: &str, tables: &mut BTreeMap<String, TableSchema>) {
        let v = self.variant;
        let olap = matches!(v, Variant::StarRocks | Variant::Doris);
        let mut stats: Vec<(String, Row)> = Vec::new();
        if olap {
            // Their information_schema.STATISTICS is empty.
            let names: Vec<String> = tables.keys().cloned().collect();
            for n in names {
                let sql = format!("SHOW INDEX FROM {}", quote_ident(Quote::Backtick, &n));
                stats.extend(
                    self.optional_rows(&sql)
                        .await
                        .into_iter()
                        .map(|r| (n.clone(), r)),
                );
            }
        } else {
            // TiDB's STATISTICS leaves SUB_PART empty; TIDB_INDEXES has it.
            let view = if v == Variant::TiDb {
                "TIDB_INDEXES"
            } else {
                "STATISTICS"
            };
            let rows = self
                .optional_rows(&format!(
                    "SELECT * FROM information_schema.{view} WHERE TABLE_SCHEMA = {dbl}"
                ))
                .await;
            stats.extend(
                rows.into_iter()
                    .filter_map(|r| Some((named(&r, &["TABLE_NAME"])?, r))),
            );
        }
        stats.sort_by_key(|(_, r)| {
            named(r, &["SEQ_IN_INDEX"])
                .and_then(|o| o.parse::<u64>().ok())
                .unwrap_or(0)
        });
        let yes = |r: &Row, names: &[&str], value: &str| {
            named(r, names).is_some_and(|x| x.eq_ignore_ascii_case(value))
        };
        let mut idx: BTreeMap<(String, String), Option<IndexDef>> = BTreeMap::new();
        let mut desc: HashMap<(String, String), Vec<String>> = HashMap::new();
        for (table, r) in &stats {
            let Some(name) = named(r, &["INDEX_NAME", "KEY_NAME"]) else {
                continue;
            };
            if name == "PRIMARY" || !tables.contains_key(table) {
                continue;
            }
            let ty = named(r, &["INDEX_TYPE"]).filter(|k| !k.is_empty());
            // GreptimeDB also lists its primary key and time index.
            if v == Variant::GreptimeDb
                && !ty.as_deref().is_some_and(|t| {
                    ["INVERTED", "FULLTEXT", "SKIPPING"].contains(&t.to_ascii_uppercase().as_str())
                })
            {
                continue;
            }
            let key = (table.clone(), name.clone());
            let entry = idx.entry(key.clone()).or_insert_with(|| {
                let (kind, mut options) = match ty.clone() {
                    Some(t) if olap => {
                        crate::structure::olap_show_index(&t, named(r, &["Properties"]).as_deref())
                    }
                    t => (t, BTreeMap::new()),
                };
                let comment = if olap {
                    named(r, &["Index_comment", "Comment"])
                } else {
                    named(r, &["INDEX_COMMENT"])
                };
                if let Some(c) = comment.filter(|c| !c.is_empty()) {
                    options.insert("COMMENT".into(), c);
                }
                if yes(r, &["IS_VISIBLE", "Visible"], "NO") {
                    options.insert("INVISIBLE".into(), "YES".into());
                }
                if yes(r, &["IGNORED"], "YES") {
                    options.insert("IGNORED".into(), "YES".into());
                }
                let mut ix = IndexDef {
                    name,
                    unique: !olap && named(r, &["NON_UNIQUE"]).as_deref() == Some("0"),
                    kind,
                    options,
                    ..Default::default()
                };
                if olap {
                    // Doris' ANN and StarRocks' VECTOR indexes.
                    crate::vectors::from_olap(v, &mut ix);
                }
                Some(ix)
            });
            let spatial = ty
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("SPATIAL"));
            // TiDB's TIDB_INDEXES writes the text NULL in both columns.
            let expression = named(r, &["EXPRESSION"]).filter(|e| !e.is_empty() && e != "NULL");
            let part = match (named(r, &["COLUMN_NAME"]), expression) {
                // Functional key part: MySQL shows its quotes escaped.
                (_, Some(e)) => Some(format!("({})", e.replace("\\'", "'"))),
                // A spatial index reports a SUB_PART it doesn't take.
                (Some(col), None) => Some(
                    match named(r, &["SUB_PART"]).filter(|n| !n.is_empty() && !spatial) {
                        Some(n) => format!("{col}({n})"),
                        None => col,
                    },
                ),
                _ => None,
            };
            match (entry.as_mut(), part) {
                (Some(ix), Some(p)) => {
                    if yes(r, &["COLLATION"], "D") {
                        desc.entry(key).or_default().push(p.clone());
                    }
                    ix.columns.push(p);
                }
                _ => *entry = None,
            }
        }
        for ((table, name), ix) in idx {
            if let (Some(mut ix), Some(t)) = (ix, tables.get_mut(&table)) {
                if let Some(d) = desc.remove(&(table, name)) {
                    ix.options.insert("desc".into(), d.join(", "));
                }
                t.indexes.push(ix);
            }
        }
    }

    /// CHECK constraints. MariaDB's CHECK_CONSTRAINTS names the table;
    /// MySQL's goes through TABLE_CONSTRAINTS (which says whether it's
    /// enforced); TiDB's says neither, so its CHECKs come from SHOW CREATE
    /// TABLE.
    async fn catalog_checks(&mut self, dbl: &str, tables: &mut BTreeMap<String, TableSchema>) {
        let v = self.variant;
        let cc = self.optional_rows(&format!("SELECT * FROM information_schema.CHECK_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = {dbl}")).await;
        if cc.is_empty() {
            return;
        }
        let with_table = cc.first().is_some_and(|r| {
            r.columns_ref()
                .iter()
                .any(|c| c.name_str().eq_ignore_ascii_case("TABLE_NAME"))
        });
        let mut owner: HashMap<String, (String, bool)> = HashMap::new();
        if !with_table {
            let sql = format!("SELECT * FROM information_schema.TABLE_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = {dbl} AND CONSTRAINT_TYPE = 'CHECK'");
            for r in self.optional_rows(&sql).await {
                if let (Some(t), Some(n)) =
                    (named(&r, &["TABLE_NAME"]), named(&r, &["CONSTRAINT_NAME"]))
                {
                    let off =
                        named(&r, &["ENFORCED"]).is_some_and(|e| e.eq_ignore_ascii_case("NO"));
                    owner.insert(n, (t, off));
                }
            }
        }
        let mut unplaced = false;
        for r in &cc {
            let (Some(name), Some(clause)) =
                (named(r, &["CONSTRAINT_NAME"]), named(r, &["CHECK_CLAUSE"]))
            else {
                continue;
            };
            let (table, off) = match named(r, &["TABLE_NAME"]) {
                Some(t) => (t, false),
                None => match owner.get(&name) {
                    Some(o) => o.clone(),
                    None => {
                        unplaced = true;
                        continue;
                    }
                },
            };
            // MySQL shows the condition's quotes escaped, like its defaults.
            let clause = if v == Variant::MariaDb {
                clause
            } else {
                clause.replace("\\'", "'")
            };
            let off = if off {
                crate::structure::NOT_ENFORCED
            } else {
                ""
            };
            // MariaDB's column CHECKs (named after the column) belong to the
            // column: only redefining it drops them.
            if named(r, &["LEVEL"]).is_some_and(|l| l.eq_ignore_ascii_case("Column")) {
                if let Some(c) = tables
                    .get_mut(&table)
                    .and_then(|t| t.columns.iter_mut().find(|c| c.name == name))
                {
                    c.data_type =
                        format!("{}{}{clause})", c.data_type, crate::structure::COLUMN_CHECK);
                    continue;
                }
            }
            if let Some(t) = tables.get_mut(&table) {
                t.checks.push(dbine_driver::CheckDef {
                    name: Some(name),
                    expression: format!("{clause}{off}"),
                });
            }
        }
        if unplaced {
            let names: Vec<String> = tables.keys().cloned().collect();
            for n in names {
                if let Some(create) = self.show_create_table(&n).await {
                    if let Some(t) = tables.get_mut(&n) {
                        t.checks = crate::structure::create_checks(&create);
                    }
                }
            }
        }
        for t in tables.values_mut() {
            t.checks.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }

    /// The database's sequences, with their CREATE where the catalog is
    /// all there is to build it from (OceanBase, Databend; `None` elsewhere:
    /// SHOW CREATE SEQUENCE gives it).
    async fn sequences(&mut self, db: &str) -> Vec<(String, Option<String>)> {
        let dbl = lit(db);
        match self.variant {
            Variant::OceanBase => {
                // By owner: `DBA_OB_SEQUENCE_OBJECTS` names the database
                // only by id in 4.4 (no `DATABASE_NAME`, so nothing came
                // back); the older query stays for versions without
                // `DBA_SEQUENCES`.
                let mut rows = self
                    .optional_rows(&format!(
                        "SELECT * FROM oceanbase.DBA_SEQUENCES WHERE SEQUENCE_OWNER = {dbl}"
                    ))
                    .await;
                if rows.is_empty() {
                    rows = self
                        .optional_rows(&format!(
                            "SELECT * FROM oceanbase.DBA_OB_SEQUENCE_OBJECTS WHERE DATABASE_NAME = {dbl}"
                        ))
                        .await;
                }
                rows.iter()
                    .filter_map(|r| {
                        let name = named(r, &["SEQUENCE_NAME"])?;
                        let g = |n: &[&str], d: &str| named(r, n).unwrap_or_else(|| d.to_string());
                        let flag = |n: &str| {
                            named(r, &[n]).is_some_and(|f| {
                                f.eq_ignore_ascii_case("YES")
                                    || f == "1"
                                    || f.eq_ignore_ascii_case("Y")
                            })
                        };
                        let ddl = crate::structure::oceanbase_sequence(
                            &name,
                            [
                                // DBA_SEQUENCES has the next value to hand out, as
                                // Oracle's DDL starts a recreated sequence from.
                                &g(&["START_WITH", "START_VALUE", "LAST_NUMBER"], "1"),
                                &g(&["INCREMENT_BY"], "1"),
                                &g(&["MIN_VALUE"], "1"),
                                &g(&["MAX_VALUE"], "9223372036854775807"),
                                &g(&["CACHE_SIZE"], "0"),
                            ],
                            flag("CYCLE_FLAG"),
                            flag("ORDER_FLAG"),
                        );
                        Some((name, Some(ddl)))
                    })
                    .collect()
            }
            Variant::Databend => self
                .optional_rows("SHOW SEQUENCES")
                .await
                .iter()
                .filter_map(|r| {
                    let name = named(r, &["name"])?;
                    let ddl = crate::structure::databend_sequence(
                        &name,
                        named(r, &["start"]).as_deref(),
                        named(r, &["interval", "increment"]).as_deref(),
                        named(r, &["comment"]).as_deref(),
                    );
                    Some((name, Some(ddl)))
                })
                .collect(),
            _ => {
                let sql = format!("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = {dbl} AND TABLE_TYPE = 'SEQUENCE'");
                self.optional_rows(&sql)
                    .await
                    .iter()
                    .filter_map(|r| Some((at(r, 0)?, None)))
                    .collect()
            }
        }
    }

    async fn show_create_table(&mut self, name: &str) -> Option<String> {
        let obj = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: name.to_string(),
        };
        self.show_create("TABLE", &obj, "Create Table")
            .await
            .ok()
            .flatten()
    }

    /// What only SHOW CREATE TABLE says: full-text parsers (MySQL,
    /// MariaDB), GreptimeDB's index settings, StarRocks / Doris bloom
    /// filter columns.
    async fn show_create_details(&mut self, tables: &mut BTreeMap<String, TableSchema>) {
        let v = self.variant;
        let fulltext = |t: &TableSchema| {
            t.indexes.iter().any(|i| {
                i.kind
                    .as_deref()
                    .is_some_and(|k| k.eq_ignore_ascii_case("FULLTEXT"))
            })
        };
        // Vector indexes' settings (MariaDB's M and DISTANCE, TiDB's distance
        // function, OceanBase's WITH, SingleStore's INDEX_OPTIONS).
        let vectors_here = |t: &TableSchema| {
            t.columns
                .iter()
                .any(|c| crate::vectors::meta(v, &c.data_type).is_some())
        };
        let names: Vec<String> = tables
            .iter()
            .filter(|(_, t)| match v {
                Variant::MySql => fulltext(t),
                Variant::MariaDb | Variant::OceanBase => fulltext(t) || vectors_here(t),
                Variant::TiDb => vectors_here(t),
                Variant::GreptimeDb
                | Variant::StarRocks
                | Variant::Doris
                | Variant::SingleStore => true,
                _ => false,
            })
            .map(|(n, _)| n.clone())
            .collect();
        for n in names {
            let Some(create) = self.show_create_table(&n).await else {
                continue;
            };
            // Rollups: DESC … ALL lists every index of the table with its fields.
            let mut desc_all = Vec::new();
            if matches!(v, Variant::StarRocks | Variant::Doris) {
                let sql = format!("DESC {} ALL", quote_ident(Quote::Backtick, &n));
                let mut last = String::new();
                for r in self.optional_rows(&sql).await {
                    let index = named(&r, &["IndexName"]).unwrap_or_default();
                    if !index.is_empty() {
                        last = index.clone();
                    }
                    desc_all.push((
                        index,
                        if last.is_empty() {
                            String::new()
                        } else {
                            named(&r, &["Field"]).unwrap_or_default()
                        },
                    ));
                }
            }
            let Some(t) = tables.get_mut(&n) else {
                continue;
            };
            match v {
                Variant::GreptimeDb => {
                    for (col, kind, opts) in crate::structure::greptime_indexes(&create) {
                        if kind == "VECTOR" {
                            // Not in SHOW INDEX: only the column's line says it.
                            t.indexes.push(crate::vectors::greptime_index(&col, opts));
                            continue;
                        }
                        if let Some(ix) = t.indexes.iter_mut().find(|i| {
                            i.kind
                                .as_deref()
                                .is_some_and(|k| k.eq_ignore_ascii_case(&kind))
                                && i.columns == [col.clone()]
                        }) {
                            ix.options.extend(opts);
                        }
                    }
                    // Table options (ttl, append_mode, compaction…);
                    // compaction.override is the server's own mark.
                    t.options.extend(
                        crate::structure::greptime_with(&create)
                            .into_iter()
                            .filter(|(k, _)| k != "compaction.override"),
                    );
                }
                Variant::StarRocks | Variant::Doris => {
                    if let Some(b) = crate::structure::olap_properties(&create)
                        .get("bloom_filter_columns")
                        .filter(|b| !b.trim().is_empty())
                    {
                        t.options.insert(
                            "bloom_filter_columns".into(),
                            crate::structure::column_set(b),
                        );
                    }
                    let cols: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
                    for (name, columns) in crate::structure::olap_rollups(&n, &cols, &desc_all) {
                        t.indexes.push(IndexDef {
                            name,
                            columns,
                            kind: Some("ROLLUP".into()),
                            ..Default::default()
                        });
                    }
                    t.indexes.sort_by(|a, b| a.name.cmp(&b.name));
                }
                Variant::SingleStore => {
                    let k = crate::structure::singlestore_keys(&create);
                    let mut drop_names = vec!["__SHARDKEY".to_string(), "__UNORDERED".to_string()];
                    for (key, part) in [("shard_key", &k.shard), ("sort_key", &k.sort)] {
                        if let Some((name, parts)) = part {
                            drop_names.push(name.clone());
                            if !parts.is_empty() {
                                t.options.insert(key.into(), parts.clone());
                            }
                        }
                    }
                    if let Some(ty) = k.table_type {
                        t.options.insert("table_type".into(), ty);
                    }
                    // Shard and sort keys are table settings, not indexes.
                    t.indexes.retain(|i| !drop_names.contains(&i.name));
                    for ix in &mut t.indexes {
                        if k.hash.contains(&ix.name) {
                            ix.kind = Some("HASH".into());
                        } else if let Some((_, version)) =
                            k.fulltext.iter().find(|(n, _)| *n == ix.name)
                        {
                            ix.kind = Some("FULLTEXT".into());
                            if let Some(ver) = version {
                                ix.options.insert("VERSION".into(), ver.clone());
                            }
                        } else {
                            // SKIPLIST / COLUMNSTORE: the storage's own kind.
                            ix.kind = None;
                        }
                    }
                }
                _ => {
                    for (ix_name, parser) in crate::structure::fulltext_parsers(&create) {
                        if let Some(ix) = t.indexes.iter_mut().find(|i| i.name == ix_name) {
                            ix.options.insert("WITH PARSER".into(), parser);
                        }
                    }
                }
            }
            if matches!(
                v,
                Variant::MariaDb | Variant::TiDb | Variant::OceanBase | Variant::SingleStore
            ) {
                let found = crate::vectors::from_create(v, &create);
                if !found.is_empty() {
                    for vix in found {
                        t.indexes.retain(|i| i.name != vix.name);
                        t.indexes.push(vix);
                    }
                    t.indexes.sort_by(|a, b| a.name.cmp(&b.name));
                }
            }
        }
    }

    /// Manticore: no catalog; DESCRIBE per table.
    async fn describe_schema(&mut self) -> Result<Vec<TableSchema>> {
        let mut out = Vec::new();
        let mut tables: Vec<String> = self
            .relations("")
            .await?
            .into_iter()
            .filter(|o| o.kind == kinds::TABLE)
            .map(|o| o.name)
            .collect();
        tables.sort();
        for name in tables {
            let obj = ObjectRef {
                kind: kinds::TABLE.into(),
                schema: None,
                name: name.clone(),
            };
            let cols = self.columns_from_describe(&obj).await?;
            // Table settings (morphology, min_infix_len…) change how it's
            // indexed; a float_vector's KNN settings are its vector index.
            let (options, indexes) = match self.show_create_table(&name).await {
                Some(create) => (
                    crate::structure::manticore_settings(&create),
                    crate::vectors::manticore_indexes(&create),
                ),
                None => (BTreeMap::new(), Vec::new()),
            };
            out.push(TableSchema {
                options,
                indexes,
                kind: kinds::TABLE.into(),
                name,
                columns: cols
                    .into_iter()
                    .map(|c| ColumnDef {
                        name: c.name,
                        data_type: c.data_type,
                        nullable: c.nullable,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            });
        }
        Ok(out)
    }

    async fn explain_script(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let version = match self.rows("SELECT VERSION()").await {
            Ok(rows) => rows.first().and_then(|r| at(r, 0)).unwrap_or_default(),
            Err(_) => String::new(),
        };
        let flavor = Flavor::detect(self.variant, &version);
        if analyze && !flavor.can_analyze() {
            out.messages.push(
                "Este servidor no da cifras reales en EXPLAIN: se muestran los planes estimados."
                    .into(),
            );
        }
        for stmt in plan::split_keeping_hints(self.variant, sql) {
            let kind = plan::classify(&stmt);
            match (analyze, kind) {
                (false, StmtKind::Other) => {
                    out.messages
                        .push(format!("Sin plan (no se ejecutó): {}", plan::short(&stmt)));
                }
                (false, _) => {
                    let p = self.plan_of(flavor, &stmt, false).await?;
                    out.plans.push(p);
                }
                (true, StmtKind::Read) if flavor.can_analyze() => {
                    self.run(&stmt, max_rows, out).await?;
                    let p = self.plan_of(flavor, &stmt, true).await?;
                    out.plans.push(p);
                }
                (true, StmtKind::Other) => self.run(&stmt, max_rows, out).await?,
                (true, _) => {
                    let p = self.plan_of(flavor, &stmt, false).await?;
                    out.plans.push(p);
                    self.run(&stmt, max_rows, out).await?;
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn plan_of(
        &mut self,
        flavor: Flavor,
        stmt: &str,
        actual: bool,
    ) -> Result<Plan> {
        match flavor {
            Flavor::MySqlTree { .. } => {
                let q = if actual {
                    format!("EXPLAIN ANALYZE {stmt}")
                } else {
                    format!("EXPLAIN FORMAT=TREE {stmt}")
                };
                let (_, rows) = self.string_rows(&q).await?;
                let raw = first_column(&rows);
                if raw.contains("not executable by iterator executor") {
                    let (header, rows) = self.string_rows(&format!("EXPLAIN {stmt}")).await?;
                    return Ok(plan::tabular(stmt, &header, &rows));
                }
                Ok(plan::mysql_tree(stmt, &raw, actual))
            }
            Flavor::MariaDb => {
                let q = if actual {
                    format!("ANALYZE FORMAT=JSON {stmt}")
                } else {
                    format!("EXPLAIN FORMAT=JSON {stmt}")
                };
                let (_, rows) = self.string_rows(&q).await?;
                plan::maria_json(stmt, &first_column(&rows), actual).map_err(Error::Query)
            }
            Flavor::TiDb => {
                let q = if actual {
                    format!("EXPLAIN ANALYZE {stmt}")
                } else {
                    format!("EXPLAIN FORMAT='brief' {stmt}")
                };
                let (header, rows) = self.string_rows(&q).await?;
                Ok(plan::tidb(stmt, &header, &rows, actual))
            }
            Flavor::Plain => {
                let (header, rows) = self.string_rows(&format!("EXPLAIN {stmt}")).await?;
                if header.len() == 1 {
                    Ok(plan::text_lines(stmt, &first_column(&rows)))
                } else {
                    Ok(plan::tabular(stmt, &header, &rows))
                }
            }
        }
    }

    /// Column names and every cell as text ("NULL" for NULL).
    pub(crate) async fn string_rows(
        &mut self,
        sql: &str,
    ) -> Result<(Vec<String>, Vec<Vec<String>>)> {
        let mut result = self.conn.query_iter(sql).await.map_err(err)?;
        let header: Vec<String> = result
            .columns()
            .map(|c| c.iter().map(|c| c.name_str().into_owned()).collect())
            .unwrap_or_default();
        let mut rows = Vec::new();
        while let Some(row) = result.next().await.map_err(err)? {
            rows.push(
                (0..row.len())
                    .map(|i| at(&row, i).unwrap_or_else(|| "NULL".into()))
                    .collect(),
            );
        }
        result.drop_result().await.map_err(err)?;
        Ok((header, rows))
    }
}

/// The first cell of each row, one per line.
fn first_column(rows: &[Vec<String>]) -> String {
    rows.iter()
        .filter_map(|r| r.first().cloned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A `DELIMITER` line (mysql CLI client command) in the script.
fn has_delimiter_command(sql: &str) -> bool {
    sql.lines().any(|l| {
        l.trim_start()
            .get(..10)
            .is_some_and(|w| w.eq_ignore_ascii_case("delimiter "))
    })
}

fn warnings_note(n: u16) -> Option<String> {
    (n > 0).then(|| format!("{n} advertencia(s); SHOW WARNINGS para verlas"))
}

#[async_trait]
impl Session for MySqlSession {
    /// "Verificar sintaxis": each query and DML statement goes to a server
    /// prepare (COM_STMT_PREPARE: one statement, never run), closed at once
    /// (and out of mysql_async's statement cache). DDL isn't sent. Engines
    /// whose prepare isn't known to parse the whole statement (StarRocks,
    /// Doris, VeloDB, Databend, GreptimeDB, Manticore) answer unsupported.
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        use dbine_driver::syntax::{issue_from, units_to_check};
        if !self.variant.binds() {
            return Err(Error::Unsupported(
                "este motor no verifica la sintaxis en el servidor".into(),
            ));
        }
        let d = self.dialect().await;
        let units = dbine_driver::sql::split_script(sql, &d);
        let mut report = dbine_driver::SyntaxReport::default();
        let deadline = dbine_driver::syntax::Deadline::start();
        for (i, u) in units_to_check(&units, &d, crate::CHECKED) {
            if !report.in_time(deadline, i) {
                continue;
            }
            let issue = match self.conn.prep(u.text.as_str()).await {
                Ok(stmt) => {
                    if let Err(e) = self.conn.close(stmt).await {
                        tracing::debug!("mysql: closing a prepared statement: {e}");
                    }
                    None
                }
                Err(e) => issue_from(i, &u.text, 0, stmt_err(&u.text, e), crate::is_syntax)?,
            };
            report.parsed(i, issue);
        }
        Ok(report)
    }

    async fn server_version(&mut self) -> Result<String> {
        let rows = self.rows("SELECT VERSION()").await?;
        let version = rows.first().and_then(|r| at(r, 0)).unwrap_or_default();
        Ok(crate::cloud_auth::with_identity(
            version,
            self.identity.as_deref(),
        ))
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        if self.variant.single_namespace() {
            return Ok(vec!["Manticore".into()]);
        }
        Ok(self
            .rows("SHOW DATABASES")
            .await?
            .iter()
            .filter_map(|r| at(r, 0))
            .collect())
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let db = if self.variant.single_namespace() {
            String::new()
        } else {
            match self.current_database().await {
                Some(db) => db,
                None => return Ok(Vec::new()),
            }
        };
        let mut out = self.relations(&db).await?;
        let dbl = lit(&db);
        if self.variant == Variant::StarRocks {
            let rows = self
                .optional_rows(&format!(
                    "SELECT TABLE_NAME FROM information_schema.materialized_views WHERE TABLE_SCHEMA = {dbl}"
                ))
                .await;
            let mvs: Vec<String> = rows.iter().filter_map(|r| at(r, 0)).collect();
            out.retain(|o| !mvs.contains(&o.name));
            out.extend(mvs.into_iter().map(|name| DbObject {
                kind: kinds::MATERIALIZED_VIEW.into(),
                schema: None,
                name,
                parent: None,
            }));
        }
        if self.variant.has_routines() {
            let rows = self
                .optional_rows(&format!(
                    "SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {dbl}"
                ))
                .await;
            out.extend(rows.iter().filter_map(|r| {
                let kind = if at(r, 1)?.eq_ignore_ascii_case("PROCEDURE") {
                    kinds::PROCEDURE
                } else {
                    kinds::FUNCTION
                };
                Some(DbObject {
                    kind: kind.into(),
                    schema: None,
                    name: at(r, 0)?,
                    parent: None,
                })
            }));
        }
        if self.variant.has_triggers() {
            let rows = self
                .optional_rows(&format!(
                    "SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {dbl}"
                ))
                .await;
            out.extend(rows.iter().filter_map(|r| {
                Some(DbObject {
                    kind: kinds::TRIGGER.into(),
                    schema: None,
                    name: at(r, 0)?,
                    parent: at(r, 1),
                })
            }));
        }
        if self.variant.has_sequences() {
            let names: Vec<String> = self
                .sequences(&db)
                .await
                .into_iter()
                .map(|(n, _)| n)
                .collect();
            out.extend(names.into_iter().map(|name| DbObject {
                kind: kinds::SEQUENCE.into(),
                schema: None,
                name,
                parent: None,
            }));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn list_objects_page(&mut self, query: &ObjectQuery) -> Result<ObjectPage> {
        let unsupported =
            || Error::Unsupported("este motor todavía no lista sus objetos por páginas".into());
        let Some(catalog) = crate::objects_page::catalog(self.variant) else {
            return Err(unsupported());
        };
        let Some(db) = self.current_database().await else {
            return Ok(ObjectPage::default());
        };
        let Some(page) = crate::objects_page::page_query(&catalog, &db, query) else {
            return Ok(ObjectPage::default());
        };
        match self
            .conn
            .exec::<Row, _, _>(page.sql.as_str(), page.params.clone())
            .await
        {
            Ok(rows) => Ok(page.page(&rows)),
            // A catalog this server lacks or hides: the app pages
            // `list_objects`, which reads what it has.
            Err(e) => {
                tracing::debug!("{:?}: objects by page: {e}", self.variant);
                Err(unsupported())
            }
        }
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        if self.variant != Variant::Manticore {
            match self.columns_from_info_schema(obj).await {
                Ok(c) if !c.is_empty() => return Ok(c),
                Ok(_) => {}
                Err(e) => tracing::debug!("{:?}: information_schema.COLUMNS: {e}", self.variant),
            }
        }
        self.columns_from_describe(obj).await
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        // OceanBase and Databend don't show a sequence's CREATE: it's built from the catalog.
        if obj.kind == kinds::SEQUENCE
            && matches!(self.variant, Variant::OceanBase | Variant::Databend)
        {
            let db = self.current_database().await.unwrap_or_default();
            return Ok(self
                .sequences(&db)
                .await
                .into_iter()
                .find(|(n, _)| *n == obj.name)
                .and_then(|(_, d)| d));
        }
        let attempts: &[(&str, &str)] = match obj.kind.as_str() {
            kinds::TABLE => &[("TABLE", "Create Table")],
            kinds::VIEW => &[("VIEW", "Create View"), ("TABLE", "Create Table")],
            kinds::MATERIALIZED_VIEW => &[
                ("MATERIALIZED VIEW", "Create Materialized View"),
                ("TABLE", "Create Table"),
            ],
            kinds::PROCEDURE => &[("PROCEDURE", "Create Procedure")],
            kinds::FUNCTION => &[("FUNCTION", "Create Function")],
            kinds::TRIGGER => &[("TRIGGER", "SQL Original Statement")],
            // MariaDB answers in "Create Table", TiDB in "Create Sequence".
            kinds::SEQUENCE => &[("SEQUENCE", "Create Table")],
            _ => &[],
        };
        let mut last = None;
        for (what, column) in attempts {
            match self.show_create(what, obj, column).await {
                Ok(Some(d)) => return Ok(Some(d)),
                Ok(None) => {}
                Err(e) => last = Some(e),
            }
        }
        match last {
            // A table the engine can't describe as DDL: the app builds one.
            Some(e) if obj.kind == kinds::TABLE => {
                tracing::debug!("{:?}: SHOW CREATE TABLE: {e}", self.variant);
                Ok(None)
            }
            Some(e) => Err(e),
            None => Ok(None),
        }
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        select_top(
            Quote::Backtick,
            Limit::Limit,
            obj.schema(),
            &obj.name,
            limit,
        )
    }

    /// From what the session knows: no statement on the user's connection
    /// (see [`MySqlSession::dialect`]).
    async fn effective_script_dialect(&mut self) -> Result<Option<dbine_driver::ScriptDialect>> {
        Ok(Some(self.dialect().await))
    }

    async fn execute(&mut self, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        // A protected read dropped half-way left the session read-only.
        self.settle_dropped_read().await?;
        self.cancelled.store(false, Ordering::SeqCst);
        let errors_before = out.errors.len();
        if crate::vectors::may_change_columns(sql) {
            self.vector_columns.clear();
        }
        if out.sink.is_some() {
            // An export's rows aren't kept to settle later: the vector
            // columns of what it reads are known before they come.
            self.look_up_before(sql).await;
        }
        let res = if self.variant == Variant::Manticore || has_delimiter_command(sql) {
            // One statement per request: Manticore takes no more, and a
            // `DELIMITER` is the client's to apply (the server reads it as
            // an error).
            let mut res = Ok(());
            if self.variant == Variant::Manticore {
                for stmt in manticore_statements(sql) {
                    res = self.run(&stmt, max_rows, out).await;
                    if res.is_err() {
                        break;
                    }
                }
            } else {
                for unit in self.units(sql).await {
                    // Where it failed, in `sql`.
                    res = match self.run(&unit.text, max_rows, out).await {
                        Err(Error::Statement(se)) => {
                            Err(Error::Statement(Box::new(moved_error(*se, &unit))))
                        }
                        res => res,
                    };
                    if res.is_err() {
                        break;
                    }
                }
            }
            res
        } else if matches!(self.variant, Variant::StarRocks | Variant::Doris)
            && olap_schema_change(sql)
        {
            // A table takes one schema change job at a time: a single
            // ALTER / CREATE INDEX / DROP INDEX waits for the one running
            // (scripts like "Comparar esquemas" send several in a row).
            let start = std::time::Instant::now();
            loop {
                match self.run(sql, max_rows, out).await {
                    Err(e)
                        if e.is_query()
                            && olap_busy(&e.to_string())
                            && start.elapsed() < OLAP_WAIT
                            && !self.cancelled.load(Ordering::SeqCst) =>
                    {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    }
                    res => break res,
                }
            }
        } else {
            self.run_whole(sql, max_rows, out).await
        };
        // What the statements did to the sql_mode, from their text.
        let ran = res.is_ok() && out.errors.len() == errors_before;
        self.follow_sql_mode(sql, ran);
        if self.cancelled.swap(false, Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        // `USE other`: the tab follows the session's new database.
        let uses = !self.variant.single_namespace() && {
            let stmts = self.statements_of(sql).await;
            !stmts.is_empty() && {
                let d = self.dialect().await;
                stmts
                    .iter()
                    .any(|s| leading_keyword(s, &d).as_deref() == Some("use"))
            }
        };
        if uses {
            let before = self.database.clone();
            if let Ok(rows) = self.rows("SELECT DATABASE()").await {
                if let Some(db) = rows.first().and_then(|r| at(r, 0)) {
                    if before.as_deref() != Some(db.as_str()) {
                        self.database = Some(db.clone());
                        out.database = Some(db);
                    }
                }
            }
        }
        res
    }

    /// One statement as a prepared statement with its values bound (`?`),
    /// on the engines whose prepared statements behave as MySQL's; the
    /// emulations that don't (Manticore, the OLAP engines) answer
    /// `Unsupported` and get literals. More than one statement or a
    /// `DELIMITER`: `Unsupported`, before anything runs.
    async fn execute_bound(
        &mut self,
        statement: &BoundStatement,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if !self.variant.binds() {
            return Err(Error::Unsupported(format!(
                "{} no recibe parámetros aparte del texto desde DBine",
                Variant::info(self.variant).name
            )));
        }
        let (sql, values) = statement.positional();
        if has_delimiter_command(&sql) || self.statements(&sql).await.len() != 1 {
            return Err(Error::Unsupported(
                "MySQL recibe los parámetros de una sentencia por vez".into(),
            ));
        }
        self.settle_dropped_read().await?;
        self.cancelled.store(false, Ordering::SeqCst);
        if crate::vectors::may_change_columns(&sql) {
            self.vector_columns.clear();
        }
        if out.sink.is_some() {
            // An export: its vector columns known before its rows come.
            self.look_up_before(&sql).await;
        }
        let params = mysql_async::Params::Positional(values.into_iter().map(bind_value).collect());
        let res = async {
            let stmt = self
                .conn
                .prep(sql.as_str())
                .await
                .map_err(|e| stmt_err(&sql, e))?;
            let from = self.query_tables(&sql);
            let names = self.statement_names(&sql);
            let hints = VectorHints::new(&self.vector_columns, self.variant, from, names);
            let read = match self.conn.exec_iter(&stmt, params).await {
                Ok(result) => {
                    read_results(result, &sql, max_rows, out, &hints, &mut Vec::new()).await
                }
                Err(e) => Err(stmt_err(&sql, e)),
            };
            if let Err(e) = self.conn.close(stmt).await {
                tracing::debug!("mysql: closing a prepared statement: {e}");
            }
            let (warned, pending) = read?;
            self.report_warnings(warned, out).await;
            self.settle_vectors(out, pending).await;
            Ok(())
        }
        .await;
        // `SET sql_mode = ?`: a value the text can't tell.
        self.follow_sql_mode(&sql, false);
        if self.cancelled.swap(false, Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        res
    }

    /// One statement as a read the server enforces (see `read_only.rs`):
    /// MySQL 5.6.5+ and MariaDB 10.0+; the other engines answer
    /// Unsupported and the app asks for approval instead.
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if !self.protected_reads().await {
            return Err(Error::Unsupported(
                "este motor no asegura lecturas de solo lectura en el servidor".into(),
            ));
        }
        let d = self.dialect().await;
        if let Some(word) = crate::read_only::refusal(statement, &d) {
            return Err(Error::Query(format!(
                "Lectura protegida: se bloqueó {word}. Solo se permite una lectura (SELECT, WITH, SHOW, EXPLAIN…), sin INTO OUTFILE ni bloqueos."
            )));
        }
        self.settle_dropped_read().await?;
        // START TRANSACTION would commit the user's open transaction.
        if self.transaction_state().await? == Some(TxState::Open) {
            return Err(Error::Query("Hay una transacción abierta en esta sesión: confirmala o deshacela antes de una lectura protegida.".into()));
        }
        self.cancelled.store(false, Ordering::SeqCst);
        let res = self.server_read_only(statement, max_rows, out).await;
        if self.cancelled.swap(false, Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        res
    }

    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        if !self.variant.has_transactions() {
            return Ok(None);
        }
        // The last OK packet's status says it; after an error there's none
        // (a deadlock rolls the transaction back): ask with a no-op.
        if self.conn.last_ok_packet().is_none() {
            self.conn.query_drop("DO 0").await.map_err(err)?;
        }
        let open = self.conn.last_ok_packet().is_some_and(|ok| {
            ok.status_flags()
                .contains(StatusFlags::SERVER_STATUS_IN_TRANS)
        });
        Ok(Some(if open { TxState::Open } else { TxState::Idle }))
    }

    /// `SET autocommit`: off, the first statement opens a transaction that
    /// stays open until COMMIT / ROLLBACK. Turning it back on commits the
    /// open one (the server does).
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if !self.variant.has_transactions() {
            return if on {
                Ok(())
            } else {
                Err(Error::Unsupported(
                    "este motor no permite transacciones manuales desde DBine".into(),
                ))
            };
        }
        self.conn
            .query_drop(if on {
                "SET autocommit = 1"
            } else {
                "SET autocommit = 0"
            })
            .await
            .map_err(err)
    }

    async fn commit(&mut self) -> Result<()> {
        if !self.variant.has_transactions() {
            return Err(Error::Unsupported(
                "este motor no permite transacciones manuales desde DBine".into(),
            ));
        }
        self.conn.query_drop("COMMIT").await.map_err(err)
    }

    async fn rollback(&mut self) -> Result<()> {
        if !self.variant.has_transactions() {
            return Err(Error::Unsupported(
                "este motor no permite transacciones manuales desde DBine".into(),
            ));
        }
        self.conn.query_drop("ROLLBACK").await.map_err(err)
    }

    /// Plans per statement (optimizer hints are kept when splitting).
    ///
    /// Estimated, nothing runs: MySQL 8.0.16+ `EXPLAIN FORMAT=TREE` (the
    /// single-table UPDATE/DELETE it can't draw fall back to the tabular
    /// EXPLAIN), MariaDB `EXPLAIN FORMAT=JSON`, TiDB `EXPLAIN
    /// FORMAT='brief'`, anything else plain `EXPLAIN`.
    ///
    /// Actual: each statement runs as with `execute`; a read then runs a
    /// second time under MySQL's `EXPLAIN ANALYZE` (8.0.18+), MariaDB's
    /// `ANALYZE FORMAT=JSON` or TiDB's `EXPLAIN ANALYZE`. Writes get their
    /// estimated plan before they run (those commands would apply them
    /// again). Engines without an analyzing EXPLAIN give estimated plans.
    async fn explain(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if self.variant == Variant::Manticore {
            return Err(Error::Unsupported(
                "Manticore Search no ofrece planes de ejecución por SQL".into(),
            ));
        }
        self.cancelled.store(false, Ordering::SeqCst);
        let res = self.explain_script(sql, analyze, max_rows, out).await;
        if self.cancelled.swap(false, Ordering::SeqCst) {
            return Err(Error::Cancelled);
        }
        res
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        self.snapshot().await
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        if !self.variant.has_lock_waits() {
            return Err(Error::Unsupported(
                "este motor no informa bloqueos entre sesiones".into(),
            ));
        }
        self.blocking_chains().await
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        if !crate::security::supported(self.variant) {
            return Err(Error::Unsupported(
                "este motor no administra usuarios desde DBine".into(),
            ));
        }
        crate::security::principals(self).await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        if !crate::security::supported(self.variant) {
            return Err(Error::Unsupported(
                "este motor no administra usuarios desde DBine".into(),
            ));
        }
        crate::security::grants(self, principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        if !crate::security::supported(self.variant) {
            return Err(Error::Unsupported(
                "este motor no administra usuarios desde DBine".into(),
            ));
        }
        Ok(crate::security::privileges::privileges(self).await)
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        if !crate::processes::can_kill(self.variant) {
            return Err(Error::Unsupported(
                "este motor no permite terminar sesiones desde DBine".into(),
            ));
        }
        self.kill_connection(id).await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        crate::processes::processes(self).await
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        crate::processes::cancel(self, id).await
    }

    async fn own_process_id(&mut self) -> Result<Option<String>> {
        Ok(crate::eta::own_id(self))
    }

    async fn statement_progress(
        &mut self,
        id: &str,
    ) -> Result<Option<dbine_driver::StatementProgress>> {
        crate::eta::progress(self, id).await
    }

    async fn statement_stats(&mut self, sql: &str) -> Result<Option<dbine_driver::StatementStats>> {
        crate::eta::stats(self, sql).await
    }

    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        crate::top_statements::read(self, opts).await
    }

    async fn statement_plan(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
    ) -> Result<dbine_driver::StatementPlan> {
        crate::top_statements::plan(self, which).await
    }

    async fn plan_force_script(
        &mut self,
        which: &dbine_driver::StatementPlanRef,
        force: bool,
    ) -> Result<String> {
        crate::top_statements::force_script(self, which, force).await
    }

    /// The server's variables and configuration, plugins and the
    /// database's options (see `settings`): catalog reads only.
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        crate::settings::read(self, database).await
    }

    async fn jobs(&mut self) -> Result<dbine_driver::jobs::JobList> {
        crate::jobs::list(self).await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::jobs::JobDetail> {
        crate::jobs::detail(self, id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::jobs::JobRun>> {
        crate::jobs::runs(self, id, limit).await
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        crate::jobs::run(self, id).await
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        crate::jobs::stop(self, id).await
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        crate::jobs::set_enabled(self, id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        crate::jobs::script(self, id).await
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        crate::scheduler::info(self).await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        crate::scheduler::items(self, kind).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        crate::scheduler::form(self, kind, id).await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        crate::scheduler::script(self, kind, id, values).await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        crate::scheduler::save(self, kind, id, values).await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        crate::scheduler::delete_script(self, kind, id).await
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        crate::scheduler::delete(self, kind, id).await
    }

    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<String> {
        crate::scheduler::action_script(self, kind, id, action).await
    }

    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<()> {
        crate::scheduler::action(self, kind, id, action).await
    }

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        crate::scheduler::logs(self).await
    }

    async fn profiler_start(
        &mut self,
        opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        let (state, started) = crate::profiler::start(self, opts).await?;
        self.profiler = Some(state);
        Ok(started)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        let mut state = self
            .profiler
            .take()
            .ok_or_else(|| Error::State("el profiler no está iniciado".into()))?;
        let r = crate::profiler::poll(self, &mut state).await;
        self.profiler = Some(state);
        r
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        match self.profiler.take() {
            Some(state) => crate::profiler::stop(self, state).await,
            None => Ok(()),
        }
    }

    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        crate::backup::history(self, database).await
    }

    /// The cell editor's foreign-key list: `LOWER(…) LIKE LOWER(?)`, the
    /// search bound (a string literal with its backslashes escaped where the
    /// engine doesn't bind).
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
            "mysql",
            table,
            key_columns,
            label_column,
            search,
            limit,
        )
        .await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        if self.variant == Variant::Manticore {
            self.describe_schema().await
        } else {
            self.catalog_schema().await
        }
    }

    async fn create_database(&mut self, name: &str) -> Result<()> {
        if !crate::design::capabilities(self.variant).create_database {
            return Err(Error::Unsupported(
                "este motor no crea bases desde DBine".into(),
            ));
        }
        self.conn
            .query_drop(format!(
                "CREATE DATABASE {}",
                quote_ident(Quote::Backtick, name)
            ))
            .await
            .map_err(err)
    }

    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        self.create_database_choices_impl().await
    }

    async fn create_database_with(
        &mut self,
        name: &str,
        options: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.create_database_with_impl(name, options).await
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.properties(database).await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.alter_database_impl(database, changes).await
    }

    async fn drop_database(&mut self, name: &str) -> Result<()> {
        if !crate::design::capabilities(self.variant).drop_database {
            return Err(Error::Unsupported(
                "este motor no borra bases desde DBine".into(),
            ));
        }
        if self
            .current_database()
            .await
            .is_some_and(|db| db.eq_ignore_ascii_case(name))
        {
            return Err(Error::Query(format!(
                "No se puede borrar la base «{name}» porque es la de esta sesión; conéctese a otra base para borrarla."
            )));
        }
        self.conn
            .query_drop(format!(
                "DROP DATABASE {}",
                quote_ident(Quote::Backtick, name)
            ))
            .await
            .map_err(err)
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::transfer::ReadSpec,
        sink: dbine_driver::transfer::BatchSinkRef,
    ) -> Result<u64> {
        crate::transfer::read_batches(self, spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::transfer::LoadSpec,
        _columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        crate::transfer::bulk_load(self, spec, source, progress).await
    }

    /// A `TEMPORARY` staging table loaded in bulk, then `UPDATE … JOIN` /
    /// `INSERT … SELECT` in one transaction (`dbine_driver::write`).
    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        if !self.variant.writes_staged() {
            return Err(Error::Unsupported(
                "este motor no escribe por modo desde un notebook".to_string(),
            ));
        }
        dbine_driver::write::staged_write(
            self,
            dbine_driver::write::StageFlavor::MySql,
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

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        if !self.variant.has_kill_query() {
            return None;
        }
        // Dropping the connection leaves the statement running on the
        // server; KILL QUERY from a second connection stops it.
        let (opts, conn_id, flag) = (
            self.opts.clone(),
            self.conn_id.clone(),
            self.cancelled.clone(),
        );
        let relogin = self.relogin.clone();
        let kill = if self.variant == Variant::TiDb {
            "KILL TIDB QUERY"
        } else {
            "KILL QUERY"
        };
        let rt = tokio::runtime::Handle::try_current().ok()?;
        Some(Arc::new(move || {
            let (opts, flag, id, relogin) = (
                opts.clone(),
                flag.clone(),
                conn_id.load(Ordering::SeqCst),
                relogin.clone(),
            );
            rt.spawn(async move {
                flag.store(true, Ordering::SeqCst);
                let opts = match fresh_opts(&opts, relogin.as_deref()).await {
                    Ok(o) => o,
                    Err(e) => {
                        tracing::debug!("mysql cancel: no new cloud token: {e}");
                        return;
                    }
                };
                match mysql_async::Conn::new(opts).await {
                    Ok(mut c) => {
                        if let Err(e) = c.query_drop(format!("{kill} {id}")).await {
                            tracing::debug!("mysql cancel failed: {e}");
                        }
                        let _ = c.disconnect().await;
                    }
                    Err(e) => tracing::debug!("mysql cancel connection failed: {e}"),
                }
            });
        }))
    }

    /// One cell by its row's key (see [`dbine_driver::cell`]): bound where
    /// the variant binds, else (and for a key with bytes, which don't bind
    /// as text) as the update script's literals, backslashes doubled.
    async fn cell_value(
        &mut self,
        req: &dbine_driver::CellRequest,
    ) -> Result<dbine_driver::CellValue> {
        use dbine_driver::cell::{cell_statement, read_cell, sql_cell_value, table_sql};
        let v = self.variant;
        // Manticore's tables have no database part (as its UPDATE).
        let table = if v == Variant::Manticore {
            quote_ident(Quote::Backtick, &req.table.name)
        } else {
            table_sql(Quote::Backtick, &req.table)
        };
        let binary = |c: &str| crate::design::binary_column(&req.types, c);
        let lit = |c: &str, x: &serde_json::Value| Ok(crate::design::key_literal(v, x, binary(c)));
        if req
            .key
            .iter()
            .any(|(c, x)| binary(c) && dbine_driver::json_bytes_hex(x).is_some())
        {
            let (stmt, pairs) = cell_statement(Quote::Backtick, &table, req)?;
            let text =
                stmt.render(|i| crate::design::key_literal(v, &pairs[i].1, binary(&pairs[i].0)));
            return read_cell(self, &text, &req.column, req.max_bytes).await;
        }
        sql_cell_value(self, req, Quote::Backtick, &table, &lit).await
    }

    /// `SHOW INDEX` plus the engine's usage counters (see `index_usage`).
    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        if !crate::index_usage::supported(self.variant) {
            return Ok(None);
        }
        crate::index_usage::report(self, table).await.map(Some)
    }

    /// The engine's own "Chequeo de salud" findings (see `health`).
    /// Storage-engine statistics, never a count (see `stats`).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.row_estimates_impl().await
    }

    /// Routine, view and sequence comments (see `stats`).
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        self.object_comments_impl().await
    }

    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        self.health_checks_impl(database).await
    }

    /// One query: SHOW GRANTS, or StarRocks' roles (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        crate::permissions::check(self, database).await
    }

    /// Built-in and user functions for the editor (see `functions`).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        self.function_catalog_impl().await
    }

    /// A stored routine's parameters from `information_schema.PARAMETERS`
    /// (see `functions`).
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        self.routine_parameters_impl(routine).await
    }

    /// What the object uses: the catalog where it records it (a view's
    /// tables and functions, a trigger's table, foreign keys), then its
    /// code (see `references`).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        crate::references::references(self, target, scan).await
    }

    /// What depends on the object: catalog queries filtered by it (see
    /// `dependents`), not the contract's scan of every definition.
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        crate::dependents::dependents(self, target, scan).await
    }

    /// The whole database's lineage: the catalog's views, foreign keys and
    /// triggers, and the code of routines (see `lineage`).
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        crate::lineage::lineage_graph(self, database, scope, scan).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_are_escaped() {
        assert_eq!(lit("a'b\\c"), "'a''b\\\\c'");
    }

    /// The display cap's limit: cap + 1 rows unless the session's own is
    /// lower, kept to put back; only MySQL and MariaDB servers use it.
    #[test]
    fn the_cap_limits_selects_to_one_row_past_it() {
        assert_eq!(
            CAP_SELECTS.replace("{n}", "5001"),
            "SET @dbine_select_limit = @@SESSION.sql_select_limit, SESSION sql_select_limit = \
             CAST(IF(@@SESSION.sql_select_limit < 5001, @@SESSION.sql_select_limit, 5001) AS UNSIGNED)"
        );
        assert_eq!(
            UNCAP_SELECTS,
            "SET SESSION sql_select_limit = @dbine_select_limit"
        );
        for v in Variant::ALL {
            assert_eq!(
                v.caps_selects(),
                matches!(
                    v,
                    Variant::MySql
                        | Variant::MariaDb
                        | Variant::AuroraMySql
                        | Variant::CloudSqlMySql
                ),
                "{v:?}"
            );
        }
    }

    /// A script sent whole names the statement that failed, from the result
    /// sets the statements before it answered (a CALL: its procedure's
    /// results, then its status), not the script's first line (issue #346).
    #[test]
    fn a_whole_script_error_names_the_failing_statement() {
        let d = dbine_driver::ScriptDialect::mysql();
        let sql = "-- header\nSET FOREIGN_KEY_CHECKS = 1;\nINSERT INTO a VALUES (1);\n\
                   CALL p();\nALTER TABLE b ADD CONSTRAINT f FOREIGN KEY (x) REFERENCES c (y);\n\
                   INSERT INTO a VALUES (2);";
        let runtime =
            || ScriptError::new("Can't create table `d`.`b` (errno: 150)").with_code("1005");
        let alter = sql.find("ALTER").unwrap();
        // SET, INSERT, then CALL's two results and its status.
        let e = place_error(sql, &d, &[false, false, true, true, false], runtime());
        assert_eq!((e.offset, e.line), (Some(alter), Some(5)));
        // The CALL itself failed after one of its results.
        let e = place_error(sql, &d, &[false, false, true], runtime());
        assert_eq!(e.offset, sql.find("CALL"));
        // The first statement.
        let e = place_error(sql, &d, &[], runtime());
        assert_eq!((e.offset, e.line), (sql.find("SET"), Some(2)));
        // A syntax error: where in the failing statement, not an earlier
        // statement with the same text.
        let sql = "SELECT 1 FROM t WHERE;\nSELECT 2;\nSELECT 1 FROM t WHERE;";
        let syntax = ScriptError::new(
            "You have an error in your SQL syntax; check the manual that corresponds to your \
             MariaDB server version for the right syntax to use near '' at line 1",
        )
        .with_code("1064");
        let e = place_error(sql, &d, &[true, true], syntax);
        assert_eq!((e.offset, e.line), (Some(sql.len() - 1), Some(3)));
        // One statement, or more results than statements: left as it was.
        let one = place_error("SELECT 1", &d, &[], runtime());
        assert_eq!((one.offset, one.line), (None, None));
        let more = place_error("SELECT 1; SELECT 2", &d, &[true, true, true], runtime());
        assert_eq!((more.offset, more.line), (None, None));
    }

    #[test]
    fn table_types() {
        assert_eq!(table_kind("BASE TABLE"), Some(kinds::TABLE));
        assert_eq!(table_kind("SYSTEM VERSIONED"), Some(kinds::TABLE));
        assert_eq!(table_kind("VIEW"), Some(kinds::VIEW));
        assert_eq!(table_kind("SYSTEM VIEW"), None);
        assert_eq!(table_kind("SEQUENCE"), None);
    }

    #[test]
    fn manticore_scripts_split_outside_escaped_quotes_and_comments() {
        let s = manticore_statements("INSERT INTO t VALUES ('a\\';b'); SELECT 1;\n");
        assert_eq!(s, ["INSERT INTO t VALUES ('a\\';b')", "SELECT 1"]);
        let s = manticore_statements("/* a; b */ SELECT 1; -- c; d\n# e; f\nSELECT 2 /* ' */;");
        assert_eq!(s, ["SELECT 1", "SELECT 2"]);
    }

    #[test]
    fn delimiter_lines_are_found() {
        assert!(has_delimiter_command(
            "select 1;\n  DELIMITER //\ncreate procedure p() begin end//"
        ));
        assert!(!has_delimiter_command("select 'delimiter x'"));
        assert!(!has_delimiter_command("select delimiter from t"));
    }

    #[test]
    fn defaults_become_sql() {
        let d = |raw: Option<&str>, extra: &str, ty: &str, maria: bool| {
            column_default(raw, extra, ty, maria)
        };
        assert_eq!(
            d(Some("x'y"), "", "varchar(10)", false).as_deref(),
            Some("'x''y'")
        );
        assert_eq!(
            d(Some("0.00"), "", "decimal(10,2)", false).as_deref(),
            Some("0.00")
        );
        assert_eq!(
            d(
                Some("concat(_utf8mb4\\'a\\')"),
                "DEFAULT_GENERATED",
                "varchar(9)",
                false
            )
            .as_deref(),
            Some("(concat(_utf8mb4'a'))")
        );
        assert_eq!(
            d(
                Some("CURRENT_TIMESTAMP"),
                "DEFAULT_GENERATED on update CURRENT_TIMESTAMP",
                "timestamp",
                false
            )
            .as_deref(),
            Some("CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP")
        );
        assert_eq!(
            d(Some("current_timestamp()"), "", "timestamp(3)", false).as_deref(),
            Some("current_timestamp()")
        );
        assert_eq!(d(Some("NULL"), "", "int(11)", true), None);
        assert_eq!(
            d(Some("'a'"), "", "varchar(3)", true).as_deref(),
            Some("'a'")
        );
        assert_eq!(d(None, "", "int", false), None);
    }

    #[test]
    fn olap_schema_changes_wait_only_when_alone() {
        assert!(olap_schema_change("ALTER TABLE `t` ADD ROLLUP `r` (`a`);"));
        assert!(olap_schema_change("create index i on t (a) using bitmap"));
        assert!(olap_schema_change(
            "-- StarRocks crea índices vectoriales con enable_experimental_vector activado\nCREATE INDEX `iv` ON `t` (`v`) USING VECTOR (\"dim\" = \"3\");"
        ));
        assert!(!olap_schema_change(
            "ALTER TABLE t ADD INDEX i (a); ALTER TABLE t SET (\"x\" = \"1\")"
        ));
        assert!(!olap_schema_change("SELECT 1"));
        assert!(olap_busy(
            "A schema change operation is in progress on the table docs. Please wait"
        ));
        assert!(olap_busy(
            "Table[t]'s state is not NORMAL. Do not allow doing ALTER ops"
        ));
        assert!(!olap_busy("Unknown column"));
    }

    #[test]
    fn warnings_are_summarised() {
        assert_eq!(warnings_note(0), None);
        assert!(warnings_note(2).unwrap().starts_with('2'));
    }
}
