//! One live connection. PostgreSQL-catalog variants use typed catalog
//! queries with parameters; Redshift and Denodo, whose catalogs differ,
//! use text-protocol queries against their own views. Every secondary
//! catalog query is optional: when a variant doesn't have it, the explorer
//! shows what did work instead of failing.

use crate::catalog::{
    cell, first_cell, info_type, lit, rows, statement_rows, system_schema, user_schema,
};
use crate::object_page::{self, Branch};
use crate::plan::{self, StmtKind};
use crate::references::trusts_catalog;
use crate::rustls_connect::MakeRustlsConnect;
use crate::script;
use crate::{err, Variant};
use dbine_driver::lookup;
use dbine_driver::sql::{qualified_name, select_top, Limit, Quote, ScriptStatement};
use dbine_driver::{
    async_trait, kinds, ColumnDef, ColumnInfo, DbObject, Error, KeyDef, ObjectPage, ObjectQuery,
    ObjectRef, Plan, QueryOutcome, Result, ResultColumn, ScriptError, Session, StatementResult,
    TableSchema, TxState,
};
use futures::{pin_mut, StreamExt};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_postgres::error::{DbError, SqlState};
use tokio_postgres::{Client, SimpleQueryMessage, SimpleQueryRow};

/// `sql` with the path set to the server's own schema ([`PgSession::catalog_text`])
/// and put back after it; `restore` is the session's path, as a literal.
/// `pg_temp` is named last: unnamed, it would be searched first for
/// relations and types (openGauss keeps its own order and warns).
fn pinned(v: Variant, sql: &str, restore: &str) -> String {
    let own = if v == Variant::OpenGauss {
        "pg_catalog"
    } else {
        "pg_catalog, pg_temp"
    };
    format!(
        "SET LOCAL search_path TO {own};\n{sql}\n;\nSELECT pg_catalog.set_config('search_path', {restore}, true)"
    )
}

/// [`PgSession::visible_schema`]'s query; `name` is a literal.
fn visible_schema_sql(kind: &str, name: &str) -> String {
    let (from, join, column, visible) = match kind {
        dbine_driver::kinds::FUNCTION | dbine_driver::kinds::PROCEDURE => (
            "pg_catalog.pg_proc o",
            "o.pronamespace",
            "o.proname",
            "pg_catalog.pg_function_is_visible(o.oid)",
        ),
        dbine_driver::kinds::TRIGGER => (
            "pg_catalog.pg_trigger g, pg_catalog.pg_class o",
            "o.relnamespace",
            "g.tgname",
            "g.tgrelid OPERATOR(pg_catalog.=) o.oid AND pg_catalog.pg_table_is_visible(o.oid)",
        ),
        _ => (
            "pg_catalog.pg_class o",
            "o.relnamespace",
            "o.relname",
            "pg_catalog.pg_table_is_visible(o.oid)",
        ),
    };
    format!(
        "SELECT n.nspname::pg_catalog.text FROM {from}, pg_catalog.pg_namespace n
         WHERE n.oid OPERATOR(pg_catalog.=) {join}
           AND {column} OPERATOR(pg_catalog.=) {name}::pg_catalog.name AND {visible} LIMIT 1"
    )
}

pub struct PgSession {
    pub(crate) client: Client,
    pub(crate) tls: MakeRustlsConnect,
    pub(crate) variant: Variant,
    /// Server version as `server_version_num` (e.g. 160002); 0 if unknown.
    pub(crate) version: i32,
    pub(crate) database: String,
    /// Notices from the connection task, in the order the server sent them.
    notices: mpsc::UnboundedReceiver<DbError>,
    /// The running profiler, if any.
    profiler: Option<crate::profiler::State>,
    /// `false`: manual transactions, each statement joins the transaction
    /// the first one opened (see [`Session::set_autocommit`]).
    autocommit: bool,
    /// The transaction as the statements run here left it (see
    /// [`script::next_state`]); asked to the server when it may be off.
    tx: TxState,
    /// A text of several statements controlled the transaction: the
    /// tracked state can't be trusted until the server is asked.
    tx_unsure: bool,
    /// Only the simple query protocol (a gateway or proxy that refuses the
    /// extended one, or the connection asked for it): no prepared
    /// statements or bound parameters, so the explorer inlines its values,
    /// result columns go without type names, and bulk copies are refused.
    pub(crate) simple: bool,
    /// Who signed in with a cloud token, when "Probar" asked (it goes
    /// after the version).
    pub(crate) identity: Option<String>,
    /// The certificate this session trusted with no pin yet
    /// (`Session::tls_pin_seen`).
    pub(crate) tls_pin_seen: Option<String>,
    /// Metadata reads pinned to the server's own functions, when needed.
    pub(crate) shield: crate::shield::Shield,
    /// '…' strings read backslash escapes in this session: always on
    /// Redshift, and where `standard_conforming_strings` is off (a server,
    /// database or role setting, or a SET). Read at connect and after a
    /// statement that may change it ([`PgSession::read_string_mode`]).
    pub(crate) backslash_strings: bool,
}

/// `$1`/`$2` (schema, name) resolved to a regclass; an empty schema means
/// "whatever the search_path finds".
const REGCLASS: &str = "to_regclass(CASE WHEN $1::text = '' THEN quote_ident($2::text) \
     ELSE quote_ident($1::text) || '.' || quote_ident($2::text) END)";

/// The same for servers before 9.6 (openGauss, Greenplum 6), whose
/// `to_regclass` is missing or only takes `cstring`.
const REGCLASS_OLD: &str = "(SELECT rc.oid FROM pg_class rc JOIN pg_namespace rn ON rn.oid = rc.relnamespace \
     WHERE rc.relname = $2::text AND (rn.nspname = $1::text OR ($1::text = '' AND pg_table_is_visible(rc.oid))) LIMIT 1)";

impl PgSession {
    pub(crate) fn new(
        client: Client,
        tls: MakeRustlsConnect,
        variant: Variant,
        version: i32,
        database: String,
        notices: mpsc::UnboundedReceiver<DbError>,
    ) -> Self {
        Self {
            client,
            tls,
            variant,
            version,
            database,
            notices,
            profiler: None,
            autocommit: true,
            tx: TxState::Idle,
            tx_unsure: false,
            simple: false,
            identity: None,
            tls_pin_seen: None,
            shield: Default::default(),
            backslash_strings: false,
        }
    }

    /// How the server reads this session's scripts now: psql's reading,
    /// with backslash escapes in '…' where strings take them
    /// ([`PgSession::backslash_strings`]; "…" names never do). The split
    /// and the read-only check both use it.
    pub(crate) fn dialect(&self) -> dbine_driver::sql::ScriptDialect {
        script::dialect(self.backslash_strings)
    }

    /// Whether '…' strings read backslash escapes: Redshift's always do;
    /// elsewhere `SHOW standard_conforming_strings` says (off: they do).
    /// Unlike MySQL's counters, nothing the user can read changes with it:
    /// a SHOW takes no snapshot, leaves the transaction as it was and sends
    /// no notice. A server that can't say (a transaction already aborted,
    /// which runs nothing until its ROLLBACK, read again after it) keeps
    /// what the session knew; at connect, the standard reading, its
    /// default.
    pub(crate) async fn read_string_mode(&mut self) {
        if self.variant == Variant::Redshift {
            self.backslash_strings = true;
            return;
        }
        let off = async {
            let rows = self
                .client
                .simple_query("SHOW standard_conforming_strings")
                .await
                .ok()?;
            rows.iter().find_map(|m| match m {
                tokio_postgres::SimpleQueryMessage::Row(r) => {
                    r.get(0).map(|v| v.eq_ignore_ascii_case("off"))
                }
                _ => None,
            })
        };
        if let Some(off) = off.await {
            self.backslash_strings = off;
        }
    }

    /// `pg_proc` filter for plain functions and procedures (no aggregates
    /// or window functions); `prokind` only exists since PostgreSQL 11.
    pub(crate) fn routine_filter(&self) -> &'static str {
        if self.version >= 110000 {
            "p.prokind IN ('f', 'p')"
        } else {
            "NOT p.proisagg AND NOT p.proiswindow"
        }
    }

    pub(crate) fn routine_kind(&self) -> &'static str {
        if self.version >= 110000 {
            "CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END"
        } else {
            "'function'"
        }
    }

    /// `$1`/`$2` (schema, name) as a relation oid.
    fn regclass(&self) -> &'static str {
        if self.version > 0 && self.version < 90600 && self.variant != Variant::Materialize {
            REGCLASS_OLD
        } else {
            REGCLASS
        }
    }

    /// `sql` with `$1`, `$2`… replaced by `params` as string literals, run
    /// over the simple protocol: the explorer's parameterized queries in
    /// [`Self::simple`] mode.
    async fn inlined(&self, sql: &str, params: &[&str]) -> Result<Vec<SimpleQueryRow>> {
        self.text(&inline(self.variant, sql, params)).await
    }

    /// The bulk copies need the extended protocol (prepared statements,
    /// COPY with binary rows): refused, with the reason, in simple mode.
    pub(crate) fn require_extended(&self) -> Result<()> {
        if self.simple {
            return Err(Error::Unsupported(
                "esta conexión usa solo el protocolo simple de consultas: copiar o comparar datos necesita el protocolo extendido. \
                 Si el servidor lo acepta, cambiá «Protocolo de consultas» a Automático en la conexión"
                    .into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn filter(&self, col: &str) -> String {
        user_schema(self.variant, col)
    }

    /// Rows of a text-protocol query.
    pub(crate) async fn text(&self, sql: &str) -> Result<Vec<SimpleQueryRow>> {
        if let Some(message) = self.guard(sql) {
            let msgs = self.client.simple_query(&message).await.map_err(err)?;
            return Ok(statement_rows(msgs, crate::shield::GUARDED_ROWS));
        }
        Ok(rows(self.client.simple_query(sql).await.map_err(err)?))
    }

    /// A catalog read in which every function and operator is the
    /// server's own. By the session's `search_path`, one that another user
    /// created in a schema of that path wins over a built-in whose
    /// arguments only match after a conversion, and would run as this
    /// session's user. So `sql` (one statement) goes with the path set to
    /// `pg_catalog` for that message alone: it must name every other
    /// schema, and an unqualified object has to be resolved before
    /// ([`Self::visible_schema`]). Only on the variants that keep
    /// PostgreSQL's catalog ([`trusts_catalog`]); the rest read as before.
    pub(crate) async fn catalog_text(&self, sql: &str) -> Result<Vec<SimpleQueryRow>> {
        if !trusts_catalog(self.variant) {
            return self.text(sql).await;
        }
        let now = self
            .text("SELECT pg_catalog.current_setting('search_path')")
            .await?;
        let path = now.first().and_then(|r| r.get(0)).unwrap_or_default();
        let path = lit(self.variant, path);
        // The whole message runs on the server even if this future is
        // dropped, and puts the path back itself: openGauss keeps a `SET
        // LOCAL` after the message's transaction, and the user's open
        // transaction would keep it on any server.
        let message = pinned(self.variant, sql, &path);
        match self.client.simple_query(&message).await {
            Ok(msgs) => Ok(statement_rows(msgs, 1)),
            Err(e) => {
                // The statements after the failed one didn't run. In the
                // user's transaction, the rollback it needs restores the path.
                if self.tx == TxState::Idle && !self.tx_unsure {
                    let reset =
                        format!("SELECT pg_catalog.set_config('search_path', {path}, false)");
                    if let Err(e) = self.text(&reset).await {
                        tracing::debug!("{:?}: search_path not restored: {e}", self.variant);
                    }
                }
                Err(err(e))
            }
        }
    }

    /// The schema the session's `search_path` finds `name` in: `schema` if
    /// it says one, else asked with exact built-in operators only (this
    /// read keeps the path). Empty when the path doesn't find it. `kind` is
    /// the object's: a routine, a trigger or, otherwise, a relation.
    pub(crate) async fn visible_schema(
        &self,
        kind: &str,
        schema: Option<&str>,
        name: &str,
    ) -> Result<String> {
        if let Some(s) = schema.filter(|s| !s.is_empty()) {
            return Ok(s.to_string());
        }
        if !trusts_catalog(self.variant) {
            return Ok(String::new());
        }
        let sql = visible_schema_sql(kind, &lit(self.variant, name));
        let found = self.text(&sql).await?;
        Ok(found
            .first()
            .and_then(|r| r.get(0))
            .unwrap_or_default()
            .to_string())
    }

    /// Like [`Self::text`], but a statement still running after `limit`
    /// is cancelled on the server (the monitor must never hang).
    pub(crate) async fn text_within(
        &self,
        sql: &str,
        limit: std::time::Duration,
    ) -> Result<Vec<SimpleQueryRow>> {
        let guarded = self.guard(sql);
        let query = self.client.simple_query(guarded.as_deref().unwrap_or(sql));
        futures::pin_mut!(query);
        match tokio::time::timeout(limit, &mut query).await {
            Ok(r) if guarded.is_some() => {
                Ok(statement_rows(r.map_err(err)?, crate::shield::GUARDED_ROWS))
            }
            Ok(r) => Ok(rows(r.map_err(err)?)),
            Err(_) => {
                if let Err(e) = self
                    .client
                    .cancel_token()
                    .cancel_query(self.tls.clone())
                    .await
                {
                    tracing::debug!("{:?}: cancel failed: {e}", self.variant);
                }
                // Let the cancelled statement finish so the connection is free.
                let _ = query.await;
                Err(Error::Query(format!(
                    "sin respuesta en {} s",
                    limit.as_secs()
                )))
            }
        }
    }

    /// The rows of the first query that works; the last error otherwise.
    async fn first_working(&self, queries: &[String]) -> Result<Vec<SimpleQueryRow>> {
        let mut last = None;
        for q in queries {
            match self.text(q).await {
                Ok(r) => return Ok(r),
                Err(e) => {
                    tracing::debug!("{:?}: catalog query failed: {e}", self.variant);
                    last = Some(e);
                }
            }
        }
        Err(last.expect("at least one query"))
    }

    /// Tables and views from `information_schema`, the one catalog every
    /// variant is most likely to have.
    fn info_schema_relations(&self) -> String {
        format!(
            "SELECT CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END AS kind,
                    table_schema AS sch, table_name AS name
             FROM information_schema.tables WHERE {}",
            self.filter("table_schema")
        )
    }

    /// Tables, views and materialized views from `pg_class`: `kind`,
    /// `sch` and `name`.
    fn pg_relations_sql(&self) -> String {
        format!(
            "SELECT CASE WHEN c.relkind IN ('r', 'p') THEN 'table'
                         WHEN c.relkind = 'm' THEN 'materialized_view' ELSE 'view' END AS kind,
                    n.nspname::text AS sch, c.relname::text AS name
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'p', 'v', 'm') AND {}",
            self.filter("n.nspname")
        )
    }

    /// Tables, views and materialized views from `pg_class`.
    async fn pg_relations(&self) -> Result<Vec<DbObject>> {
        let sql = self.pg_relations_sql();
        if self.simple || self.guards() {
            return Ok(self
                .text(&sql)
                .await?
                .iter()
                .map(|r| DbObject {
                    kind: s_get(r, 0),
                    schema: Some(s_get(r, 1)),
                    name: s_get(r, 2),
                    parent: None,
                })
                .collect());
        }
        let rows = self.client.query(&sql, &[]).await.map_err(err)?;
        Ok(rows
            .iter()
            .map(|r| DbObject {
                kind: r.get(0),
                schema: Some(r.get(1)),
                name: r.get(2),
                parent: None,
            })
            .collect())
    }

    /// Functions and procedures from `pg_proc`, not an extension's:
    /// `kind`, `sch`, `name` and a null `parent`.
    fn routines_sql(&self) -> String {
        format!(
            "SELECT {kind} AS kind, n.nspname::text AS sch, p.proname::text AS name, NULL::text AS parent
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE {routines} AND {filter}
               AND NOT EXISTS (SELECT 1 FROM pg_depend d
                               WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype IN ('e', 'i'))",
            kind = self.routine_kind(),
            routines = self.routine_filter(),
            filter = self.filter("n.nspname"),
        )
    }

    /// User triggers from `pg_trigger`, with their table as `parent`.
    fn triggers_sql(&self) -> String {
        format!(
            "SELECT 'trigger' AS kind, n.nspname::text AS sch, t.tgname::text AS name, c.relname::text AS parent
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE NOT t.tgisinternal AND {}",
            self.filter("n.nspname")
        )
    }

    /// Functions, procedures and triggers from `pg_proc` / `pg_trigger`.
    async fn pg_routines_and_triggers(&self) -> Vec<DbObject> {
        let mut out = Vec::new();
        for sql in [self.routines_sql(), self.triggers_sql()] {
            if self.simple || self.guards() {
                match self.text(&sql).await {
                    Ok(rows) => out.extend(rows.iter().map(|r| DbObject {
                        kind: s_get(r, 0),
                        schema: Some(s_get(r, 1)),
                        name: s_get(r, 2),
                        parent: r.get(3).map(str::to_string),
                    })),
                    Err(e) => {
                        tracing::debug!("{:?}: routines/triggers unavailable: {e}", self.variant)
                    }
                }
                continue;
            }
            match self.client.query(&sql, &[]).await {
                Ok(rows) => out.extend(rows.iter().map(|r| DbObject {
                    kind: r.get(0),
                    schema: Some(r.get(1)),
                    name: r.get(2),
                    parent: r.get(3),
                })),
                Err(e) => tracing::debug!("{:?}: routines/triggers unavailable: {e}", self.variant),
            }
        }
        out
    }

    /// Redshift's tables and views (`svv_tables`): `kind`, `sch`, `name`.
    fn redshift_relations_sql(&self) -> String {
        format!(
            "SELECT CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END AS kind,
                    table_schema AS sch, table_name AS name
             FROM svv_tables WHERE table_catalog = current_database() AND {}",
            self.filter("table_schema")
        )
    }

    /// Redshift's stored procedures and Python/SQL UDFs (`pg_proc_info` has
    /// `prokind`): `kind`, `sch`, `name`.
    fn redshift_routines_sql(&self) -> String {
        format!(
            "SELECT CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END AS kind,
                    n.nspname AS sch, p.proname AS name
             FROM pg_proc_info p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE {}",
            self.filter("n.nspname")
        )
    }

    async fn redshift_objects(&self) -> Result<Vec<DbObject>> {
        let pg_class = format!(
            "SELECT CASE WHEN c.relkind = 'r' THEN 'table' ELSE 'view' END AS kind,
                    n.nspname AS sch, c.relname AS name
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'v') AND {}",
            self.filter("n.nspname")
        );
        let mut out = text_objects(
            &self
                .first_working(&[
                    self.redshift_relations_sql(),
                    pg_class,
                    self.info_schema_relations(),
                ])
                .await?,
            true,
        );
        match self.text(&self.redshift_routines_sql()).await {
            Ok(r) => out.extend(text_objects(&r, true)),
            Err(e) => tracing::debug!("redshift: routines unavailable: {e}"),
        }
        Ok(out)
    }

    /// The streaming engines' sources and sinks: `kind`, `sch`, `name`.
    fn streaming_sql(&self) -> [String; 2] {
        match self.variant {
            Variant::RisingWave => [
                "SELECT 'source' AS kind, sc.name AS sch, s.name AS name
                 FROM rw_catalog.rw_sources s JOIN rw_catalog.rw_schemas sc ON sc.id = s.schema_id
                 WHERE s.associated_table_id IS NULL"
                    .into(),
                "SELECT 'sink' AS kind, sc.name AS sch, s.name AS name
                 FROM rw_catalog.rw_sinks s JOIN rw_catalog.rw_schemas sc ON sc.id = s.schema_id"
                    .into(),
            ],
            _ => [
                format!(
                    "SELECT 'source' AS kind, sc.name AS sch, s.name AS name
                     FROM mz_catalog.mz_sources s JOIN mz_catalog.mz_schemas sc ON sc.id = s.schema_id
                     JOIN mz_catalog.mz_databases d ON d.id = sc.database_id
                     WHERE s.id LIKE 'u%' AND s.type NOT IN ('progress', 'subsource', 'table') AND d.name = {}",
                    lit(self.variant, &self.database)
                ),
                format!(
                    "SELECT 'sink' AS kind, sc.name AS sch, s.name AS name
                     FROM mz_catalog.mz_sinks s JOIN mz_catalog.mz_schemas sc ON sc.id = s.schema_id
                     JOIN mz_catalog.mz_databases d ON d.id = sc.database_id
                     WHERE s.id LIKE 'u%' AND d.name = {}",
                    lit(self.variant, &self.database)
                ),
            ],
        }
    }

    /// Sources and sinks of the streaming engines (tables fed by a
    /// connector are listed as tables, not as sources).
    async fn streaming_objects(&self) -> Vec<DbObject> {
        let mut out = Vec::new();
        for q in self.streaming_sql() {
            match self.text(&q).await {
                Ok(rows) => out.extend(text_objects(&rows, true)),
                Err(e) => tracing::debug!("{:?}: sources/sinks unavailable: {e}", self.variant),
            }
        }
        out
    }

    /// `SHOW CREATE …` of RisingWave, Materialize and CrateDB (CrateDB only
    /// has it for tables; its views come from `information_schema`).
    async fn show_create(&self, obj: &ObjectRef) -> Result<Option<String>> {
        let q = qualified_name(Quote::Double, obj.schema(), &obj.name);
        let what = match obj.kind.as_str() {
            // H2 writes its DDL with SCRIPT, not SHOW CREATE.
            kinds::TABLE if self.variant == Variant::H2 => {
                let rows = self
                    .text(&format!("SCRIPT NODATA NOPASSWORDS NOSETTINGS TABLE {q}"))
                    .await?;
                let ddl: Vec<String> = rows
                    .iter()
                    .filter_map(|r| r.get(0).map(str::to_string))
                    .filter(|l| {
                        !l.starts_with("--")
                            && !l.starts_with("CREATE USER")
                            && !l.starts_with("CREATE SCHEMA")
                    })
                    .collect();
                return Ok((!ddl.is_empty()).then(|| ddl.join("\n")));
            }
            kinds::TABLE => "TABLE",
            kinds::VIEW if matches!(self.variant, Variant::CrateDb | Variant::H2) => {
                let sql = format!(
                    "SELECT view_definition FROM information_schema.views WHERE table_schema = {} AND table_name = {}",
                    lit(self.variant, obj.schema().unwrap_or("doc")),
                    lit(self.variant, &obj.name)
                );
                let def = self
                    .text(&sql)
                    .await?
                    .first()
                    .and_then(|r| r.get(0).map(str::to_string));
                return Ok(def.map(|d| format!("CREATE OR REPLACE VIEW {q} AS\n{d}")));
            }
            kinds::VIEW => "VIEW",
            kinds::MATERIALIZED_VIEW => "MATERIALIZED VIEW",
            crate::SOURCE => "SOURCE",
            crate::SINK => "SINK",
            _ => return Ok(None),
        };
        Ok(self
            .show_statement(&format!("SHOW CREATE {what} {q}"), "create_sql")
            .await)
    }

    async fn denodo_objects(&self) -> Result<Vec<DbObject>> {
        let get_views = format!(
            "SELECT CASE WHEN view_type = 0 THEN 'table' ELSE 'view' END AS kind, name
             FROM GET_VIEWS() WHERE input_database_name = {}",
            lit(self.variant, &self.database)
        );
        let rows = self
            .first_working(&[self.info_schema_relations(), get_views])
            .await?;
        Ok(text_objects(&rows, false))
    }

    /// Columns from `information_schema.columns` or a view shaped like it
    /// (Redshift's `svv_columns`).
    async fn info_schema_columns(&self, view: &str, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let v = self.variant;
        let schema = match obj.schema() {
            Some(s) => format!(" AND table_schema = {}", lit(v, s)),
            None if v == Variant::Denodo => String::new(),
            None => " AND table_schema = current_schema()".into(),
        };
        let sql = format!(
            "SELECT column_name, data_type, character_maximum_length, numeric_precision, numeric_scale,
                    is_nullable, column_default
             FROM {view} WHERE table_name = {}{schema} ORDER BY ordinal_position",
            lit(v, &obj.name)
        );
        let rows = self.text(&sql).await?;
        Ok(rows
            .iter()
            .map(|r| {
                let data_type = cell(r, "data_type").unwrap_or_default();
                let default_value = cell(r, "column_default");
                let auto_increment = default_value
                    .as_deref()
                    .is_some_and(|d| d.starts_with("nextval(") || d.contains("identity"));
                ColumnInfo {
                    name: cell(r, "column_name").unwrap_or_default(),
                    data_type: info_type(
                        &data_type,
                        cell(r, "character_maximum_length").as_deref(),
                        cell(r, "numeric_precision").as_deref(),
                        cell(r, "numeric_scale").as_deref(),
                    ),
                    nullable: cell(r, "is_nullable").is_none_or(|n| n.eq_ignore_ascii_case("YES")),
                    primary_key: false,
                    auto_increment,
                    default_value,
                }
            })
            .collect())
    }

    async fn denodo_columns(&self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        match self
            .info_schema_columns("information_schema.columns", obj)
            .await
        {
            Ok(c) if !c.is_empty() => return Ok(c),
            Ok(_) => {}
            Err(e) => tracing::debug!("denodo: information_schema.columns unavailable: {e}"),
        }
        let sql = format!(
            "SELECT column_name, column_vdp_type, column_is_nullable
             FROM GET_VIEW_COLUMNS() WHERE input_database_name = {} AND input_view_name = {}",
            lit(self.variant, &self.database),
            lit(self.variant, &obj.name)
        );
        let rows = self.text(&sql).await?;
        Ok(rows
            .iter()
            .map(|r| ColumnInfo {
                name: cell(r, "column_name").unwrap_or_default(),
                data_type: cell(r, "column_vdp_type").unwrap_or_default(),
                nullable: cell(r, "column_is_nullable")
                    .is_none_or(|n| n == "t" || n.eq_ignore_ascii_case("true")),
                primary_key: false,
                auto_increment: false,
                default_value: None,
            })
            .collect())
    }

    async fn pg_columns(&self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let identity = if self.version >= 100000 {
            "a.attidentity <> ''"
        } else {
            "false"
        };
        let hidden = if self.variant == Variant::Cockroach {
            // CockroachDB's implicit `rowid` key is a hidden column.
            " AND NOT EXISTS (SELECT 1 FROM information_schema.columns ic
                              WHERE ic.table_schema = n.nspname AND ic.table_name = c.relname
                                AND ic.column_name = a.attname AND ic.is_hidden = 'YES')"
        } else {
            ""
        };
        let sql = format!(
            "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull,
                    pg_get_expr(d.adbin, d.adrelid),
                    EXISTS (SELECT 1 FROM pg_index i
                            WHERE i.indrelid = a.attrelid AND i.indisprimary AND a.attnum = ANY (i.indkey)),
                    {identity}
             FROM pg_attribute a
             JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             WHERE a.attrelid = {regclass} AND a.attnum > 0 AND NOT a.attisdropped{hidden}
             ORDER BY a.attnum",
            regclass = self.regclass()
        );
        if self.simple || self.guards() {
            return Ok(self
                .inlined(&sql, &[obj.schema().unwrap_or(""), &obj.name])
                .await?
                .iter()
                .map(|r| {
                    let default_value = r.get(3).map(str::to_string);
                    let auto_increment = s_bool(r, 5)
                        || default_value
                            .as_deref()
                            .is_some_and(|d| d.starts_with("nextval(") || d == "unique_rowid()");
                    ColumnInfo {
                        name: s_get(r, 0),
                        data_type: s_get(r, 1),
                        nullable: s_bool(r, 2),
                        primary_key: s_bool(r, 4),
                        auto_increment,
                        default_value,
                    }
                })
                .collect());
        }
        let rows = self
            .client
            .query(&sql, &[&obj.schema().unwrap_or(""), &obj.name])
            .await
            .map_err(err)?;
        Ok(rows
            .iter()
            .map(|r| {
                let default_value: Option<String> = r.get(3);
                let auto_increment = r.get::<_, bool>(5)
                    || default_value
                        .as_deref()
                        .is_some_and(|d| d.starts_with("nextval(") || d == "unique_rowid()");
                ColumnInfo {
                    name: r.get(0),
                    data_type: r.get(1),
                    nullable: r.get(2),
                    primary_key: r.get(4),
                    auto_increment,
                    default_value,
                }
            })
            .collect())
    }

    async fn pg_view_definition(&self, obj: &ObjectRef) -> Result<Option<String>> {
        let sql = format!(
            "SELECT c.relkind::text, n.nspname::text, pg_get_viewdef(c.oid, true)
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.oid = {regclass} AND c.relkind IN ('v', 'm')",
            regclass = self.regclass()
        );
        let (relkind, nsp, def): (String, String, String) = if self.simple || self.guards() {
            let rows = self
                .inlined(&sql, &[obj.schema().unwrap_or(""), &obj.name])
                .await?;
            let Some(r) = rows.first() else {
                return Ok(None);
            };
            (s_get(r, 0), s_get(r, 1), s_get(r, 2))
        } else {
            let Some(r) = self
                .client
                .query_opt(&sql, &[&obj.schema().unwrap_or(""), &obj.name])
                .await
                .map_err(err)?
            else {
                return Ok(None);
            };
            (r.get(0), r.get(1), r.get(2))
        };
        let q = qualified_name(Quote::Double, Some(&nsp), &obj.name);
        let head = if relkind == "m" {
            format!("CREATE MATERIALIZED VIEW {q} AS\n")
        } else {
            format!("CREATE OR REPLACE VIEW {q} AS\n")
        };
        Ok(Some(head + &def))
    }

    async fn pg_routine_definition(&self, obj: &ObjectRef) -> Result<Option<String>> {
        // openGauss returns a record (headerlines, definition).
        let def = if self.variant == Variant::OpenGauss {
            "(pg_get_functiondef(p.oid)).definition"
        } else {
            "pg_get_functiondef(p.oid)"
        };
        let sql = format!(
            "SELECT {def}
             FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE p.proname = $2::text AND {}
               AND (n.nspname = $1::text OR ($1::text = '' AND pg_function_is_visible(p.oid)))
             ORDER BY p.oid",
            self.routine_filter()
        );
        if self.simple || self.guards() {
            return Ok(joined_text(
                self.inlined(&sql, &[obj.schema().unwrap_or(""), &obj.name])
                    .await?,
            ));
        }
        joined(
            self.client
                .query(&sql, &[&obj.schema().unwrap_or(""), &obj.name])
                .await
                .map_err(err)?,
        )
    }

    async fn pg_trigger_definition(&self, obj: &ObjectRef) -> Result<Option<String>> {
        let sql = "SELECT pg_get_triggerdef(t.oid, true)
             FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE t.tgname = $2::text AND NOT t.tgisinternal
               AND (n.nspname = $1::text OR ($1::text = '' AND pg_table_is_visible(c.oid)))
             ORDER BY c.relname";
        if self.simple || self.guards() {
            return Ok(joined_text(
                self.inlined(sql, &[obj.schema().unwrap_or(""), &obj.name])
                    .await?,
            ));
        }
        joined(
            self.client
                .query(sql, &[&obj.schema().unwrap_or(""), &obj.name])
                .await
                .map_err(err)?,
        )
    }

    /// The first cell of a `SHOW CREATE …`-like statement, `None` if the
    /// engine refuses it.
    async fn show_statement(&self, sql: &str, column: &str) -> Option<String> {
        match self.text(sql).await {
            Ok(rows) => rows.first().and_then(|r| {
                cell(r, column).or_else(|| r.get(r.len().saturating_sub(1)).map(str::to_string))
            }),
            Err(e) => {
                tracing::debug!("{:?}: {sql}: {e}", self.variant);
                None
            }
        }
    }

    async fn redshift_definition(&self, obj: &ObjectRef) -> Result<Option<String>> {
        let v = self.variant;
        let schema = obj.schema().unwrap_or("public");
        let q = qualified_name(Quote::Double, Some(schema), &obj.name);
        match obj.kind.as_str() {
            // `SHOW TABLE` / `SHOW VIEW` return the DDL (Redshift, 2022+).
            kinds::TABLE => Ok(self.show_statement(&format!("SHOW TABLE {q}"), "").await),
            kinds::VIEW => {
                if let Some(d) = self.show_statement(&format!("SHOW VIEW {q}"), "").await {
                    return Ok(Some(d));
                }
                let sql = format!(
                    "SELECT pg_get_viewdef(c.oid, true) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                     WHERE n.nspname = {} AND c.relname = {}",
                    lit(v, schema),
                    lit(v, &obj.name)
                );
                let def = first_cell(&self.client.simple_query(&sql).await.map_err(err)?);
                Ok(def.map(|d| format!("CREATE OR REPLACE VIEW {q} AS\n{d}")))
            }
            kinds::PROCEDURE | kinds::FUNCTION => {
                let sql = format!(
                    "SELECT p.prosrc FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
                     WHERE n.nspname = {} AND p.proname = {}",
                    lit(v, schema),
                    lit(v, &obj.name)
                );
                let parts: Vec<String> = self
                    .text(&sql)
                    .await?
                    .iter()
                    .filter_map(|r| r.get(0).map(str::to_string))
                    .collect();
                Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
            }
            _ => Ok(None),
        }
    }
}

impl PgSession {
    async fn explain_script(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let v = self.variant;
        let can_analyze = v.can_analyze();
        if analyze && !can_analyze {
            out.messages.push(format!(
                "{} no da cifras reales en EXPLAIN: se muestran los planes estimados.",
                v.info().name
            ));
        }
        for stmt in dbine_driver::sql::split_script(sql, &self.dialect())
            .into_iter()
            .map(|u| u.text)
        {
            let mut kind = plan::classify(&stmt);
            if kind == StmtKind::Write && !v.explains_writes() {
                if !analyze {
                    out.messages.push(format!(
                        "Sin plan ({} no explica escrituras): {}",
                        v.info().name,
                        plan::short(&stmt)
                    ));
                    continue;
                }
                kind = StmtKind::Other;
            }
            match (analyze, kind) {
                (false, StmtKind::Other) => {
                    out.messages
                        .push(format!("Sin plan (no se ejecutó): {}", plan::short(&stmt)));
                }
                (false, _) => {
                    let p = self.plan_of(&stmt, false).await?;
                    out.plans.push(p);
                }
                (true, StmtKind::Read) if can_analyze => {
                    self.run_statement(&stmt, None, max_rows, out).await?;
                    let p = self.plan_of(&stmt, true).await?;
                    out.plans.push(p);
                }
                (true, StmtKind::Other) => self.run_statement(&stmt, None, max_rows, out).await?,
                (true, _) => {
                    let p = self.plan_of(&stmt, false).await?;
                    out.plans.push(p);
                    self.run_statement(&stmt, None, max_rows, out).await?;
                }
            }
        }
        Ok(())
    }

    /// One statement, its result tagged. In manual mode, with no
    /// transaction open, a `BEGIN` goes first (unless the statement can't
    /// run in a transaction block, see [`script::no_begin`]).
    ///
    /// The simple protocol sends cells as text and the client drops each
    /// column's type, so a query is also described (Parse/Describe, nothing
    /// runs) with [`script::DESCRIBE`] in front. It goes out in the same
    /// pipeline, before the statement: no extra round trip, the statement
    /// stays the session's last activity, and a describe that fails ends
    /// with its own Sync. Only outside a transaction block, where a failure
    /// can't abort the user's transaction; inside one, a query is described
    /// after it ran (see [`script::describable_in_transaction`]).
    ///
    /// A failed statement leaves no result, as in psql: no rows or columns
    /// the server sent before the error (a division by zero on the third
    /// row, a cancelled query).
    ///
    /// `cap`: the statement (the only one of `sql`) is an editor read that
    /// stops at the display cap; it runs as a cursor where the variant has
    /// one ([`crate::cap`]), else whole.
    async fn run_statement(
        &mut self,
        sql: &str,
        cap: Option<&ScriptStatement>,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let v = self.variant;
        if cap.is_some() && self.tx_unsure {
            // A cursor's BEGIN inside a transaction it doesn't know of
            // would have its COMMIT end the user's.
            let _ = self.transaction_state().await;
        }
        let head = script::head(sql);
        let begin = !self.autocommit && self.tx == TxState::Idle && !script::no_begin(v, &head);
        let verb = script::verb(sql, &head);
        let returns_rows = match verb.as_str() {
            "select" | "values" | "table" | "show" | "explain" => true,
            "insert" | "update" | "delete" | "merge" => {
                sql.to_ascii_lowercase().contains("returning")
            }
            _ => false,
        };
        let catalog = v.has_pg_catalog();
        // Column type names come from describing the statement, which the
        // simple protocol can't do. CrateDB has no transactions (its BEGIN
        // does nothing), so a describe can't abort one.
        let idle = self.tx == TxState::Idle || v == Variant::CrateDb;
        let types = idle && catalog && returns_rows && !self.simple;
        let in_transaction = self.tx == TxState::Open && v != Variant::CrateDb;
        let first = out.results.len();
        let capped = match (cap, v.cap_cursor()) {
            (Some(u), Some(c))
                if out.sink.is_none()
                    && crate::cap::takes(&verb)
                    && !self.tx_unsure
                    && self.tx != TxState::Failed =>
            {
                let in_tx = begin || self.tx == TxState::Open;
                crate::cap::wrap(c, &u.text, max_rows, in_tx).map(|w| (c, w, u.start))
            }
            _ => None,
        };
        let client = &self.client;
        let notices = &mut self.notices;
        let describe = move || async move {
            match client.prepare(&format!("{}{sql}", script::DESCRIBE)).await {
                Ok(stmt) => Some(stmt),
                Err(e) => {
                    tracing::debug!("{v:?}: column types unavailable: {e}");
                    None
                }
            }
        };
        // Rows that go to a sink (exports, the results store, compares) leave
        // as they arrive: the statement is described first, so the sink gets
        // the columns' types and vectors and the cells already rewritten
        // (composites, CrateDB's vectors). Otherwise the describe goes out
        // in the same pipeline, before the statement, and is applied after.
        let early_describe = types && out.sink.is_some();
        let early = if early_describe {
            match describe().await {
                Some(stmt) => Some(Shape::of(client, v, stmt.columns()).await),
                None => None,
            }
        } else {
            None
        };
        let run = async {
            if begin {
                if let Err(e) = client.batch_execute("BEGIN").await {
                    return (false, Err(script::statement_error(e, "")), None);
                }
            }
            if let Some((c, w, start)) = &capped {
                match run_capped(
                    client, notices, w, *c, sql, *start, &head, &verb, max_rows, out,
                )
                .await
                {
                    Capped::Done(res, kept) => return (begin, res, Some(kept)),
                    // The wrapping failed and was undone: the statement
                    // runs the plain way.
                    Capped::Plain => out.results.truncate(first),
                }
            }
            (
                begin,
                run_script(
                    client,
                    notices,
                    sql,
                    Some(&head),
                    max_rows,
                    early.as_ref(),
                    out,
                )
                .await,
                None,
            )
        };
        let described = async {
            if !types || early_describe {
                return None;
            }
            describe().await
        };
        // Polled in this order: the describe is sent first.
        // `cursor`: the result came from the capped cursor; whether what
        // it left was undone (or ended) cleanly.
        let (stmt, (began, res, cursor)) = futures::join!(described, run);
        if began {
            self.tx = TxState::Open;
        }
        match cursor {
            // Under a savepoint, rolled back to when it failed: the user's
            // transaction is as it was, still open. Outside one, the
            // read-only transaction ended.
            Some(true) => {}
            // Undoing a failure failed too (a lost connection, mostly).
            Some(false) => self.tx_unsure = true,
            None => self.tx = script::next_state(v, self.tx, &head, res.is_ok()),
        }
        self.drain_notices(out);
        if res.is_err() && out.sink.is_none() {
            out.results.truncate(first);
        }
        let after = !types
            && !self.simple
            && in_transaction
            && catalog
            && returns_rows
            && script::describable_in_transaction(&verb)
            && matches!(&out.results[first..], [r] if !r.columns.is_empty());
        let stmt = match stmt {
            Some(s) => Some(s),
            None if res.is_ok() && after => match self
                .client
                .prepare(&format!("{}{sql}", script::DESCRIBE))
                .await
            {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::debug!("{v:?}: column types unavailable: {e}");
                    None
                }
            },
            None => None,
        };
        if let (Ok(()), Some(stmt), [r]) = (&res, stmt, &mut out.results[first..]) {
            if stmt.columns().len() == r.columns.len() {
                Shape::of(&self.client, v, stmt.columns()).await.apply(r);
            }
        }
        // RisingWave can't describe a statement with a vector column: the
        // table's own types say which columns are vectors.
        if let (Ok(()), Variant::RisingWave, [r]) = (&res, v, &mut out.results[first..]) {
            if !r.columns.is_empty() && r.columns.iter().all(|c| c.type_name.is_empty()) {
                rw_vectors(&self.client, sql, r).await;
            }
        }
        res
    }

    /// After `USE` / `SET database`: the database the server says the
    /// session is on now, for the explorer's queries and the editor tab.
    async fn follow_database(&mut self, out: &mut QueryOutcome) {
        match self.client.simple_query("SELECT current_database()").await {
            Ok(msgs) => {
                if let Some(db) = first_cell(&msgs).filter(|d| !d.is_empty()) {
                    self.database.clone_from(&db);
                    out.database = Some(db);
                }
            }
            Err(e) => tracing::debug!("{:?}: current database unknown: {e}", self.variant),
        }
        while self.notices.try_recv().is_ok() {}
    }

    /// Drops the notices queued so far (a script DBine ran on its own):
    /// they'd otherwise show with the next statement's.
    pub(crate) fn discard_notices(&mut self) {
        while self.notices.try_recv().is_ok() {}
    }

    /// Notices still queued once the statement ended.
    fn drain_notices(&mut self, out: &mut QueryOutcome) {
        while let Ok(n) = self.notices.try_recv() {
            script::notice(out, &n);
        }
    }

    /// One statement's plan; `actual` runs it under EXPLAIN ANALYZE.
    pub(crate) async fn plan_of(&self, stmt: &str, actual: bool) -> Result<Plan> {
        match self.variant {
            Variant::Cockroach => {
                let q = if actual {
                    format!("EXPLAIN ANALYZE {stmt}")
                } else {
                    format!("EXPLAIN (VERBOSE) {stmt}")
                };
                Ok(plan::cockroach_text(stmt, &self.lines(&q).await?, actual))
            }
            Variant::Redshift => Ok(plan::pg_text(
                stmt,
                &self.lines(&format!("EXPLAIN {stmt}")).await?,
                false,
            )),
            // The query as H2 will run it, with the access path in comments.
            Variant::H2 => Ok(plan::h2_text(
                stmt,
                &self.lines(&format!("EXPLAIN {stmt}")).await?,
            )),
            // Their own operator trees, as text.
            Variant::RisingWave | Variant::Materialize | Variant::CrateDb => Ok(plan::tree_text(
                stmt,
                &self.lines(&format!("EXPLAIN {stmt}")).await?,
            )),
            _ => {
                let q = if actual {
                    format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {stmt}")
                } else {
                    format!("EXPLAIN (FORMAT JSON) {stmt}")
                };
                match self.lines(&q).await {
                    Ok(raw) => plan::pg_json(stmt, &raw, actual).map_err(Error::Query),
                    Err(e) => {
                        tracing::debug!(
                            "{:?}: EXPLAIN FORMAT JSON refused, trying text: {e}",
                            self.variant
                        );
                        let q = if actual {
                            format!("EXPLAIN ANALYZE {stmt}")
                        } else {
                            format!("EXPLAIN {stmt}")
                        };
                        Ok(plan::pg_text(stmt, &self.lines(&q).await?, actual))
                    }
                }
            }
        }
    }

    /// The first cell of every row, one per line (EXPLAIN's output).
    pub(crate) async fn lines(&self, sql: &str) -> Result<String> {
        let rows = self.text(sql).await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get(0))
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

impl PgSession {
    /// `list_objects`'s first-choice catalog queries, as the branches of a
    /// page ([`object_page`]). Where one of them fails, so does the page,
    /// and the app pages `list_objects` with its fallbacks.
    fn page_branches(&self) -> Vec<Branch> {
        let v = self.variant;
        match v {
            Variant::Redshift => vec![
                Branch::column(&[kinds::TABLE, kinds::VIEW], self.redshift_relations_sql()),
                Branch::column(
                    &[kinds::PROCEDURE, kinds::FUNCTION],
                    self.redshift_routines_sql(),
                ),
            ],
            Variant::Denodo => vec![Branch::column(
                &[kinds::TABLE, kinds::VIEW],
                self.info_schema_relations(),
            )],
            Variant::H2 => {
                let mut out = vec![Branch::column(
                    &[kinds::TABLE, kinds::VIEW],
                    self.info_schema_relations(),
                )];
                out.extend(self.compare_branches());
                out
            }
            _ => {
                let mut out = vec![Branch::column(
                    &[kinds::TABLE, kinds::MATERIALIZED_VIEW, kinds::VIEW],
                    self.pg_relations_sql(),
                )];
                if v.streaming() {
                    let [sources, sinks] = self.streaming_sql();
                    out.push(Branch::column(&[crate::SOURCE], sources));
                    out.push(Branch::column(&[crate::SINK], sinks));
                } else if v != Variant::CrateDb {
                    out.push(Branch::column(
                        &[kinds::FUNCTION, kinds::PROCEDURE],
                        self.routines_sql(),
                    ));
                    out.push(Branch::column(&[kinds::TRIGGER], self.triggers_sql()).with_parent());
                }
                out.extend(self.compare_branches());
                out
            }
        }
    }
}

/// The engine takes `COLLATE "C"`, to sort by bytes as the tree does. The
/// others have no collations and already compare text that way.
fn collates_bytes(v: Variant) -> bool {
    !matches!(
        v,
        Variant::Redshift
            | Variant::Denodo
            | Variant::H2
            | Variant::CrateDb
            | Variant::Materialize
            | Variant::RisingWave
    )
}

/// Objects from a text-protocol catalog query with `kind`, `name` and,
/// when `with_schema`, `sch` columns.
fn text_objects(rows: &[SimpleQueryRow], with_schema: bool) -> Vec<DbObject> {
    rows.iter()
        .filter_map(|r| {
            Some(DbObject {
                kind: cell(r, "kind")?,
                schema: if with_schema { cell(r, "sch") } else { None },
                name: cell(r, "name")?,
                parent: None,
            })
        })
        .collect()
}

#[async_trait]
impl Session for PgSession {
    /// "Verificar sintaxis": each query and DML statement goes to a protocol
    /// Parse (`prepare`: one statement, never run; the statement is closed
    /// when dropped). DDL isn't sent.
    async fn check_syntax(&mut self, sql: &str) -> Result<dbine_driver::SyntaxReport> {
        use dbine_driver::syntax::{issue_from, units_to_check};
        if !self.variant.checks_syntax() {
            return Err(Error::Unsupported(
                "este motor no verifica la sintaxis en el servidor".into(),
            ));
        }
        if self.simple {
            return Err(Error::Unsupported(
                "esta conexión usa solo el protocolo simple: no se verifica la sintaxis en el servidor"
                    .into(),
            ));
        }
        // The user's own statements resolve names with the session's path.
        let _ = self.unshield().await;
        let units = script::split(sql);
        let mut report = dbine_driver::SyntaxReport::default();
        let deadline = dbine_driver::syntax::Deadline::start();
        for (i, u) in units_to_check(&units, &self.dialect(), script::CHECKED) {
            if !report.in_time(deadline, i) {
                continue;
            }
            let issue = match self.client.prepare(&u.text).await {
                Ok(_) => None,
                Err(e) => issue_from(
                    i,
                    &u.text,
                    0,
                    script::statement_error(e, &u.text),
                    script::is_syntax,
                )?,
            };
            report.parsed(i, issue);
        }
        Ok(report)
    }

    async fn server_version(&mut self) -> Result<String> {
        match self.client.simple_query("SELECT version()").await {
            Ok(msgs) => Ok(crate::cloud_auth::with_identity(
                first_cell(&msgs).unwrap_or_default(),
                self.identity.as_deref(),
            )),
            Err(e) if self.variant == Variant::Denodo => {
                tracing::debug!("denodo: version() unavailable: {e}");
                Ok("Denodo".into())
            }
            Err(e) => Err(err(e)),
        }
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<String>> = async {
            let mut queries = vec![
            "SELECT datname FROM pg_database WHERE NOT datistemplate AND datallowconn ORDER BY 1"
                .to_string(),
        ];
            match self.variant {
                Variant::Redshift => {
                    queries.push("SELECT datname FROM pg_database ORDER BY 1".into())
                }
                Variant::Denodo => queries.push("SELECT db_name FROM GET_DATABASES()".into()),
                _ => {}
            }
            match self.first_working(&queries).await {
                Ok(rows) => Ok(rows
                    .iter()
                    .filter_map(|r| r.get(0).map(str::to_string))
                    .filter(|d| !matches!(d.as_str(), "template0" | "template1" | "padb_harvest"))
                    .collect()),
                Err(e) if self.variant.info_schema_only() => {
                    tracing::debug!("{:?}: no database list: {e}", self.variant);
                    Ok(vec![self.database.clone()])
                }
                Err(e) => Err(e),
            }
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<DbObject>> = async {
            let mut out = match self.variant {
                Variant::Redshift => self.redshift_objects().await?,
                Variant::Denodo => self.denodo_objects().await?,
                Variant::H2 => {
                    let mut out =
                        text_objects(&self.text(&self.info_schema_relations()).await?, true);
                    out.extend(self.compare_objects().await);
                    out
                }
                _ => {
                    let mut out = match self.pg_relations().await {
                        Ok(r) => r,
                        Err(e) => {
                            tracing::debug!(
                                "{:?}: pg_class unavailable, using information_schema: {e}",
                                self.variant
                            );
                            text_objects(&self.text(&self.info_schema_relations()).await?, true)
                        }
                    };
                    let v = self.variant;
                    if v.streaming() {
                        out.extend(self.streaming_objects().await);
                    } else if v != Variant::CrateDb {
                        out.extend(self.pg_routines_and_triggers().await);
                    }
                    out.extend(self.compare_objects().await);
                    out
                }
            };
            // One per kind, schema and name (overloaded functions; a trigger
            // name on several tables keeps the first table), in a total order.
            out.sort_by(|a, b| {
                (&a.schema, &a.name, &a.kind, &a.parent)
                    .cmp(&(&b.schema, &b.name, &b.kind, &b.parent))
            });
            out.dedup_by(|a, b| a.kind == b.kind && a.schema == b.schema && a.name == b.name);
            Ok(out)
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    /// One page with one catalog query: `list_objects`'s queries, each
    /// narrowed by the filters and the cursor ([`object_page`]). When the
    /// query fails on a first page (a catalog this variant lacks), the
    /// answer is `Unsupported` and the app pages `list_objects`, which
    /// falls back or skips what's missing.
    async fn list_objects_page(&mut self, query: &ObjectQuery) -> Result<ObjectPage> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<ObjectPage> = async {
            let v = self.variant;
            let dialect = object_page::Dialect {
                collate: if collates_bytes(v) {
                    " COLLATE \"C\""
                } else {
                    ""
                },
                schemaless: v == Variant::Denodo,
            };
            let Some(p) = object_page::plan(&self.page_branches(), query, dialect)? else {
                return Ok(ObjectPage::default());
            };
            // Bound over the extended protocol; inlined as literals where the
            // explorer only speaks the simple one: the connection asked for it,
            // or the engine's catalog is read that way (H2 can't send these
            // columns in binary; Redshift's and Denodo's, as `list_objects`).
            let rows = if (self.simple || self.guards()) || !v.has_pg_catalog() {
                let params: Vec<&str> = p.params.iter().map(String::as_str).collect();
                self.inlined(&p.sql, &params).await.map(|rows| {
                    rows.iter()
                        .map(|r| [0, 1, 2, 3].map(|i| r.get(i).map(str::to_string)))
                        .collect()
                })
            } else {
                object_page::query(&self.client, &p).await.map_err(err)
            };
            match rows {
                Ok(rows) => Ok(object_page::page(rows, query)),
                Err(e) if query.after.is_none() => {
                    tracing::debug!("{v:?}: no objects by page: {e}");
                    Err(object_page::unsupported())
                }
                Err(e) => Err(e),
            }
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    /// Every schema of the session's database, the empty ones too:
    /// `pg_namespace` (Materialize scopes it to the database and its
    /// ambient `mz_*` schemas), `information_schema.schemata` where there
    /// is no `pg_catalog` worth asking (H2, CrateDB) or it fails. Denodo has
    /// no schemas.
    async fn list_schemas(&mut self) -> Result<Option<Vec<dbine_driver::SchemaInfo>>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Option<Vec<dbine_driver::SchemaInfo>>> = async {
            let v = self.variant;
            if v == Variant::Denodo {
                return Ok(None);
            }
            let mut queries = Vec::new();
            if !matches!(v, Variant::H2 | Variant::CrateDb) {
                queries.push("SELECT nspname FROM pg_namespace ORDER BY 1".to_string());
            }
            queries
                .push("SELECT schema_name FROM information_schema.schemata ORDER BY 1".to_string());
            let rows = self.first_working(&queries).await?;
            let mut out: Vec<dbine_driver::SchemaInfo> = rows
                .iter()
                .filter_map(|r| r.get(0).map(str::to_string))
                .map(|name| dbine_driver::SchemaInfo {
                    system: system_schema(v, &name),
                    name,
                })
                .collect();
            out.dedup_by(|a, b| a.name == b.name);
            Ok(Some(out))
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let risk = self.at_risk().await?;
        let found;
        let obj = if risk {
            found = self.resolved(obj).await?;
            &found
        } else {
            obj
        };
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<ColumnInfo>> = async {
            match self.variant {
                Variant::Redshift => self.info_schema_columns("svv_columns", obj).await,
                Variant::Denodo => self.denodo_columns(obj).await,
                _ => match self.pg_columns(obj).await {
                    Ok(c) => Ok(c),
                    Err(e) => {
                        tracing::debug!(
                            "{:?}: pg_attribute unavailable, using information_schema: {e}",
                            self.variant
                        );
                        self.info_schema_columns("information_schema.columns", obj)
                            .await
                    }
                },
            }
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let risk = self.at_risk().await?;
        let found;
        let obj = if risk {
            found = self.resolved(obj).await?;
            &found
        } else {
            obj
        };
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Option<String>> = async {
            if crate::compare::KINDS.contains(&obj.kind.as_str()) {
                return self.compare_definition(obj).await;
            }
            match self.variant {
                Variant::Redshift => return self.redshift_definition(obj).await,
                Variant::Denodo => {
                    let q = format!(
                        "DESC VQL VIEW {}",
                        dbine_driver::sql::quote_ident(Quote::Double, &obj.name)
                    );
                    return Ok(self.show_statement(&q, "result").await);
                }
                Variant::RisingWave | Variant::Materialize | Variant::CrateDb | Variant::H2 => {
                    return self.show_create(obj).await
                }
                Variant::Cockroach
                    if matches!(
                        obj.kind.as_str(),
                        kinds::TABLE | kinds::VIEW | kinds::MATERIALIZED_VIEW
                    ) =>
                {
                    let q = qualified_name(Quote::Double, obj.schema(), &obj.name);
                    if let Some(d) = self
                        .show_statement(&format!("SHOW CREATE {q}"), "create_statement")
                        .await
                    {
                        return Ok(Some(d));
                    }
                }
                _ => {}
            }
            match obj.kind.as_str() {
                kinds::VIEW | kinds::MATERIALIZED_VIEW => self.pg_view_definition(obj).await,
                kinds::PROCEDURE | kinds::FUNCTION => self.pg_routine_definition(obj).await,
                kinds::TRIGGER => self.pg_trigger_definition(obj).await,
                // No CREATE TABLE from PostgreSQL itself: the app builds one.
                _ => Ok(None),
            }
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    /// The functions this server offers: `pg_proc` where the variant
    /// keeps PostgreSQL's catalog, its own catalog or a static one where it
    /// doesn't (see [`crate::functions`]).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::FunctionInfo>> =
            async { crate::functions::catalog(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    /// A user's routine's parameters, one signature per overload: `pg_proc`
    /// where the variant keeps PostgreSQL's catalog, its own catalog on
    /// Redshift and H2 (see [`crate::functions::routines`]).
    async fn routine_parameters(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<dbine_driver::RoutineSignature>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result = crate::functions::routines(self, routine).await;
        self.leave_read(entered).await;
        result
    }

    /// The cell editor's foreign-key list: `ILIKE` on every variant, the
    /// search as the variant's own string literal (the simple protocol has
    /// no bound values), on the protected path like the catalog reads, so
    /// an operator or function of another user never runs in its place.
    async fn lookup_rows(
        &mut self,
        table: &ObjectRef,
        key_columns: &[String],
        label_column: Option<&str>,
        search: &str,
        limit: u32,
    ) -> Result<Vec<lookup::LookupRow>> {
        let style = lookup::LookupStyle {
            quote: Quote::Double,
            limit: dbine_driver::aggregate::RowLimit::Limit,
            contains: lookup::Contains::Ilike,
        };
        let from = qualified_name(Quote::Double, table.schema(), &table.name);
        let statement =
            lookup::lookup_statement(&style, &from, key_columns, label_column, search, limit)?;
        let statement = crate::shield::own_contains(self.variant, statement);
        let variant = self.variant;
        let literal = move |s: &str| lit(variant, s);
        let risk = self.data_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result =
            lookup::run_lookup(self, &statement, &literal, key_columns, label_column).await;
        self.leave_read(entered).await;
        result
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        select_top(Quote::Double, Limit::Limit, obj.schema(), &obj.name, limit)
    }

    /// The editor hands it one statement at a time (`PerStatement`): it gets
    /// its tag, its column types and a positioned error, and in manual mode
    /// a `BEGIN` first when no transaction is open. Other callers may send
    /// several statements, which the server runs as one implicit
    /// transaction (Materialize's go one by one, see [`one_by_one`]).
    async fn execute(&mut self, sql: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let res = self.execute_text(sql, max_rows, out).await;
        if script::may_change_string_mode(sql) {
            self.read_string_mode().await;
        }
        res
    }

    async fn effective_script_dialect(
        &mut self,
    ) -> Result<Option<dbine_driver::sql::ScriptDialect>> {
        Ok(Some(self.dialect()))
    }

    /// Plans per statement (the script is split with PostgreSQL's lexer).
    ///
    /// Estimated: `EXPLAIN (FORMAT JSON)` for each statement EXPLAIN takes
    /// (reads and DML); nothing runs, and other statements (DDL, SET…) are
    /// skipped with a message.
    ///
    /// Actual: each statement runs as with `execute`. A read then runs a
    /// second time under `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` to get
    /// its figures (so reads execute twice); a write gets its estimated plan
    /// before it runs, never EXPLAIN ANALYZE, which would apply it twice.
    ///
    /// Variants: CockroachDB answers with its `•` text tree (`EXPLAIN
    /// (VERBOSE)` / `EXPLAIN ANALYZE`); Redshift only with the estimated
    /// text plan; a variant that refuses `FORMAT JSON` falls back to the
    /// text format. Denodo has no EXPLAIN.
    async fn explain(
        &mut self,
        sql: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // The user's own statements run with the session's path.
        let _ = self.unshield().await;
        if self.variant == Variant::Denodo {
            return Err(Error::Unsupported(
                "Denodo no ofrece planes de ejecución (EXPLAIN) por esta conexión".into(),
            ));
        }
        while self.notices.try_recv().is_ok() {}
        let res = self.explain_script(sql, analyze, max_rows, out).await;
        self.drain_notices(out);
        res
    }

    async fn transaction_state(&mut self) -> Result<Option<TxState>> {
        if !self.variant.manual_transactions() {
            return Ok(None);
        }
        if self.variant.probes_transaction() && (self.tx != TxState::Idle || self.tx_unsure) {
            // CockroachDB says it; elsewhere a transaction block's now() is
            // its start, not this statement's.
            let cockroach = self.variant == Variant::Cockroach;
            let probe = if cockroach {
                "SHOW TRANSACTION STATUS"
            } else {
                "SELECT now() <> statement_timestamp()"
            };
            match self.client.simple_query(probe).await {
                Ok(msgs) => {
                    let cell = crate::catalog::first_cell(&msgs).unwrap_or_default();
                    self.tx = match cell.as_str() {
                        "Aborted" => TxState::Failed,
                        "t" | "true" => TxState::Open,
                        "NoTxn" | "f" | "false" => TxState::Idle,
                        _ if cockroach => TxState::Open,
                        _ => TxState::Idle,
                    };
                }
                Err(e) if e.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => {
                    self.tx = TxState::Failed
                }
                Err(e) => tracing::debug!("{:?}: transaction state unknown: {e}", self.variant),
            }
            self.tx_unsure = false;
        }
        Ok(Some(self.tx))
    }

    /// Off: the next statement opens a transaction (psql's `AUTOCOMMIT
    /// off`). On: an open transaction is committed first, as JDBC does.
    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        // The user's own statements run with the session's path.
        let _ = self.unshield().await;
        if !on && !self.variant.manual_transactions() {
            return Err(Error::Unsupported(format!(
                "{} no admite transacciones manuales desde DBine",
                self.variant.info().name
            )));
        }
        if on && !self.autocommit {
            self.commit().await?;
        }
        self.autocommit = on;
        Ok(())
    }

    /// COMMIT; an aborted transaction can only roll back, and that's an
    /// error: nothing was committed.
    async fn commit(&mut self) -> Result<()> {
        // The user's own statements run with the session's path.
        let _ = self.unshield().await;
        let state = self.transaction_state().await?.unwrap_or(self.tx);
        if state == TxState::Idle {
            return Ok(());
        }
        let res = self.client.batch_execute("COMMIT").await;
        self.tx = TxState::Idle;
        while self.notices.try_recv().is_ok() {}
        res.map_err(crate::err)?;
        if state == TxState::Failed {
            return Err(Error::State(
                "La transacción tenía un error y se deshizo (ROLLBACK): no se confirmó ningún cambio.".into(),
            ));
        }
        Ok(())
    }

    async fn rollback(&mut self) -> Result<()> {
        // The user's own statements run with the session's path.
        let _ = self.unshield().await;
        if self.transaction_state().await?.unwrap_or(self.tx) == TxState::Idle {
            return Ok(());
        }
        let res = self.client.batch_execute("ROLLBACK").await;
        self.tx = TxState::Idle;
        while self.notices.try_recv().is_ok() {}
        res.map_err(crate::err)
    }

    /// `START TRANSACTION READ ONLY`, a check that the server says the
    /// transaction is read-only (a query, so its snapshot is taken and a
    /// later `SET TRANSACTION READ WRITE` / `set_config(
    /// 'transaction_read_only', 'off', …)` fails), the statement, `ROLLBACK`.
    ///
    /// One statement: it is parsed first as an extended-protocol Parse
    /// (prepared, nothing runs), which the server refuses when the text
    /// holds more than one statement ("cannot insert multiple commands
    /// into a prepared statement"). The same text then runs over the
    /// simple protocol, so its rows come as the server's text, exactly as
    /// `execute` shows them (the extended protocol here only gives binary
    /// rows); the server parses it the same way, in the same transaction,
    /// so it is the one statement it accepted. Should it disagree, a second
    /// statement would still run inside the read-only transaction.
    ///
    /// The transaction can't stop what runs outside it, and the driver
    /// refuses those statements before they reach the server: COPY (`TO
    /// PROGRAM`, files), `dblink*` and `pg_background*` (another session,
    /// with its own transaction), transaction control, `SET`/`RESET` and
    /// `set_config` (CockroachDB lets a statement turn its transaction
    /// read-write; PostgreSQL refuses it once the snapshot is taken),
    /// `PREPARE`/`DEALLOCATE`, `DISCARD`, `LOAD`, `CHECKPOINT`. The
    /// read-only guard the caller runs first covers the functions with
    /// effects outside the transaction (advisory locks, cancelling
    /// backends…).
    ///
    /// A future dropped half-way (a timeout, the caller gave up) queues a
    /// `ROLLBACK` on the connection, which runs after what is in flight: the
    /// session is never left inside the read-only transaction.
    async fn run_read_only(
        &mut self,
        statement: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // The user's own statements run with the session's path.
        let _ = self.unshield().await;
        let v = self.variant;
        if !v.enforces_read_only() {
            return Err(Error::Unsupported(format!(
                "{} no asegura lecturas de solo lectura en el servidor",
                v.info().name
            )));
        }
        if self.simple {
            return Err(Error::Unsupported(
                "esta conexión usa solo el protocolo simple de consultas: no se puede asegurar una sola sentencia de solo lectura".into(),
            ));
        }
        if let Some(why) = read_only_refusal(statement, &self.dialect()) {
            return Err(Error::Query(why));
        }
        // START TRANSACTION inside an open transaction joins it (with a
        // warning) and the ROLLBACK would undo the user's work.
        let state = if self.tx != TxState::Idle || self.tx_unsure {
            self.transaction_state().await?.unwrap_or(self.tx)
        } else {
            self.tx
        };
        if state != TxState::Idle {
            return Err(Error::State(OPEN_TRANSACTION.into()));
        }
        while self.notices.try_recv().is_ok() {}
        self.client
            .batch_execute("START TRANSACTION READ ONLY")
            .await
            .map_err(crate::err)?;
        // The warning arrives before the command completes.
        let mut nested = false;
        while let Ok(n) = self.notices.try_recv() {
            nested |= n.code() == &SqlState::ACTIVE_SQL_TRANSACTION;
        }
        if nested {
            self.tx = TxState::Open;
            return Err(Error::State(OPEN_TRANSACTION.into()));
        }
        let guard = RollbackOnDrop(Some(&self.client));
        let res =
            read_only_statement(&self.client, &mut self.notices, v, statement, max_rows, out).await;
        guard.disarm();
        let rolled = self.client.batch_execute("ROLLBACK").await;
        while self.notices.try_recv().is_ok() {}
        res?;
        rolled.map_err(crate::err)
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<TableSchema>> = async {
            match self.schema_of_database().await {
                Ok(t) => Ok(t),
                // Denodo may lack information_schema: its own column list per view.
                Err(e) if self.variant == Variant::Denodo => {
                    tracing::debug!("denodo: information_schema unavailable: {e}");
                    let mut out = Vec::new();
                    for o in self
                        .list_objects()
                        .await?
                        .into_iter()
                        .filter(|o| o.kind == kinds::TABLE)
                    {
                        let obj = ObjectRef {
                            kind: o.kind.clone(),
                            schema: None,
                            name: o.name.clone(),
                        };
                        let cols = self.denodo_columns(&obj).await?;
                        let pk: Vec<String> = cols
                            .iter()
                            .filter(|c| c.primary_key)
                            .map(|c| c.name.clone())
                            .collect();
                        out.push(TableSchema {
                            kind: o.kind,
                            name: o.name,
                            primary_key: (!pk.is_empty()).then_some(KeyDef {
                                name: None,
                                columns: pk,
                            }),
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
                Err(e) => Err(e),
            }
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn create_database(&mut self, name: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async {
            if self.variant == Variant::Denodo {
                return Err(Error::Unsupported(
                    "las bases de Denodo se crean desde Denodo".into(),
                ));
            }
            if self.variant == Variant::CrateDb {
                return Err(Error::Unsupported(
                    "CrateDB tiene una sola base por clúster: se organizan en esquemas".into(),
                ));
            }
            if self.variant == Variant::H2 {
                return Err(Error::Unsupported(
                    "H2 crea la base al conectarse a un nombre nuevo (con -ifNotExists)".into(),
                ));
            }
            self.create_db(name).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn create_database_choices(&mut self) -> Result<Vec<dbine_driver::FieldChoices>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::FieldChoices>> =
            async { self.create_database_choices_impl().await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::DatabaseProperties> =
            async { self.properties(database).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { self.alter_database_impl(database, changes).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn create_database_with(
        &mut self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> =
            async { self.create_database_with_impl(name, options).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn drop_database(&mut self, name: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async {
            if self.variant == Variant::Denodo {
                return Err(Error::Unsupported(
                    "las bases de Denodo se borran desde Denodo".into(),
                ));
            }
            if self.variant == Variant::CrateDb {
                return Err(Error::Unsupported(
                    "CrateDB tiene una sola base por clúster: se organizan en esquemas".into(),
                ));
            }
            if self.variant == Variant::H2 {
                return Err(Error::Unsupported(
                    "H2 no borra bases por SQL: se borran sus archivos (o DROP ALL OBJECTS)".into(),
                ));
            }
            self.drop_db(name).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::MonitorSnapshot> =
            async { Ok(crate::monitor::snapshot(self).await) }.await;
        self.leave_read(entered).await;
        result.map(|mut snapshot| {
            snapshot.notes.extend(self.shield_note());
            snapshot
        })
    }

    async fn blocking(&mut self) -> Result<Vec<dbine_driver::BlockedSession>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::BlockedSession>> =
            async { crate::blocking::blocking(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn kill_session(&mut self, id: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::blocking::kill(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::ServerProcess>> =
            async { crate::processes::processes(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::processes::cancel(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    // Fully qualified reads (see `eta`): no shield around them.
    async fn own_process_id(&mut self) -> Result<Option<String>> {
        crate::eta::own_id(self).await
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

    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result = crate::settings::read(self, database).await;
        self.leave_read(entered).await;
        result
    }

    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::JobList> = async { crate::jobs::list(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::JobDetail> =
            async { crate::jobs::detail(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::JobRun>> =
            async { crate::jobs::runs(self, id, limit).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::jobs::run(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn stop_job(&mut self, id: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::jobs::stop(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::jobs::set_enabled(self, id, enabled).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<String> = async { crate::jobs::script(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::SchedulerInfo> =
            async { crate::scheduler::info(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::SchedulerList> =
            async { crate::scheduler::items(self, kind).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::ObjectForm> =
            async { crate::scheduler::form(self, kind, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<String> =
            async { crate::scheduler::script(self, kind, id, values).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<Option<String>> =
            async { crate::scheduler::save(self, kind, id, values).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<String> =
            async { crate::scheduler::delete_script(self, kind, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::scheduler::delete(self, kind, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<String> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<String> =
            async { crate::scheduler::action_script(self, kind, id, action).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        _values: &dbine_driver::FormValues,
    ) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> =
            async { crate::scheduler::action(self, kind, id, action).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn run_job_from(&mut self, id: &str, step: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::scheduler::run_from(self, id, step).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async { crate::scheduler::clear_history(self, id).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn backups(&mut self, database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::BackupEntry>> =
            async { crate::backup::history(self, database).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::Principal>> =
            async { crate::security::principals(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::Grant>> =
            async { crate::security::grants(self, principal).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::Privilege>> =
            async { crate::security::grantable(self).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn profiler_start(
        &mut self,
        opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<dbine_driver::ProfilerStarted> = async {
            let (state, started) = crate::profiler::start(self, opts).await?;
            self.profiler = Some(state);
            Ok(started)
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::ProfiledStatement>> = async {
            let mut state = self
                .profiler
                .take()
                .ok_or_else(|| Error::State("el profiler no está iniciado".into()))?;
            let r = crate::profiler::poll(self, &mut state).await;
            self.profiler = Some(state);
            r
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        let risk = self.action_risk().await?;
        let entered = self.enter_read(risk).await?;
        let result: Result<()> = async {
            match self.profiler.take() {
                Some(state) => crate::profiler::stop(self, state).await,
                None => Ok(()),
            }
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        let risk = self.data_risk().await?;
        let found;
        let spec = if risk {
            let mut named = spec.clone();
            named.table = self.resolved(&spec.table).await?;
            found = named;
            &found
        } else {
            spec
        };
        let entered = self.enter_read(risk).await?;
        let result: Result<u64> = async {
            self.require_extended()?;
            crate::transfer::read_batches(self, spec, sink).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        _columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        let risk = self.data_risk().await?;
        let found;
        let spec = if risk {
            let mut named = spec.clone();
            named.table = self.resolved(&spec.table).await?;
            found = named;
            &found
        } else {
            spec
        };
        let entered = self.enter_read(risk).await?;
        let result: Result<u64> = async {
            self.require_extended()?;
            crate::transfer::bulk_load(self, spec, source, progress).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    /// A temporary staging table loaded with `COPY`, then `UPDATE … FROM` /
    /// `INSERT … SELECT` in one transaction (`dbine_driver::write`).
    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        let risk = self.data_risk().await?;
        let found;
        let spec = if risk {
            let mut named = spec.clone();
            named.table = self.resolved(&spec.table).await?;
            found = named;
            &found
        } else {
            spec
        };
        let entered = self.enter_read(risk).await?;
        let result: Result<dbine_driver::WriteResult> = async {
            self.require_extended()?;
            if !crate::transfer::bulk_capable(self.variant) {
                return Err(Error::Unsupported(format!(
                    "{} no tiene COPY FROM STDIN",
                    self.variant.info().name
                )));
            }
            let tx = self.variant.manual_transactions();
            let table = qualified_name(Quote::Double, spec.table.schema(), &spec.table.name);
            let names = dbine_driver::write::Names {
                count: crate::shield::Sys::of(self.variant).n("count"),
                equals: self.equals(&table, &spec.key).await?,
            };
            dbine_driver::write::staged_write_with(
                self,
                dbine_driver::write::StageFlavor::Postgres,
                spec,
                columns,
                source,
                progress,
                tx,
                &names,
            )
            .await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    fn as_any(&mut self) -> Option<&mut (dyn std::any::Any + Send)> {
        Some(self)
    }

    async fn key_range(
        &mut self,
        table: &ObjectRef,
        column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        let risk = self.data_risk().await?;
        let found;
        let table = if risk {
            found = self.resolved(table).await?;
            &found
        } else {
            table
        };
        let entered = self.enter_read(risk).await?;
        let result: Result<Option<(i64, i64, u64)>> = async {
            self.require_extended()?;
            crate::delta::key_range(self, table, column).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn delta_summary(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
    ) -> Result<Vec<dbine_driver::BucketSum>> {
        let risk = self.data_risk().await?;
        let found;
        let spec = if risk {
            let mut named = spec.clone();
            named.table = self.resolved(&spec.table).await?;
            found = named;
            &found
        } else {
            spec
        };
        let entered = self.enter_read(risk).await?;
        let result: Result<Vec<dbine_driver::BucketSum>> = async {
            self.require_extended()?;
            crate::delta::summary(self, spec).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    async fn delta_apply(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
        buckets: &[i64],
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::DeltaResult> {
        let risk = self.data_risk().await?;
        let found;
        let spec = if risk {
            let mut named = spec.clone();
            named.table = self.resolved(&spec.table).await?;
            found = named;
            &found
        } else {
            spec
        };
        let entered = self.enter_read(risk).await?;
        let result: Result<dbine_driver::DeltaResult> = async {
            self.require_extended()?;
            crate::delta::apply(self, spec, buckets, columns, source, progress).await
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin_seen.clone()
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        // Dropping the client doesn't stop the query on the server; a
        // cancel request does. It may be called off the runtime's threads.
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        let rt = tokio::runtime::Handle::try_current().ok()?;
        Some(Arc::new(move || {
            let (token, tls) = (token.clone(), tls.clone());
            rt.spawn(async move {
                if let Err(e) = token.cancel_query(tls).await {
                    tracing::debug!("postgres cancel failed: {e}");
                }
            });
        }))
    }

    /// One query per variant: role attributes, predefined roles, system
    /// privileges (see `permissions`).
    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::Permissions> =
            async { crate::permissions::check(self, database).await }.await;
        self.leave_read(entered).await;
        result
    }

    async fn index_usage(
        &mut self,
        table: &ObjectRef,
    ) -> Result<Option<dbine_driver::IndexUsageReport>> {
        let risk = self.at_risk().await?;
        let found;
        let table = if risk {
            found = self.resolved(table).await?;
            &found
        } else {
            table
        };
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Option<dbine_driver::IndexUsageReport>> = async {
            if !crate::index_usage::supported(self.variant) {
                return Ok(None);
            }
            self.index_usage_report(table).await.map(Some)
        }
        .await;
        self.leave_read(entered).await;
        result
    }

    /// The engine's own "Chequeo de salud" findings (see `health`).
    async fn health_checks(
        &mut self,
        database: &str,
    ) -> Result<Vec<dbine_driver::health::HealthCheck>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::health::HealthCheck>> =
            async { self.health_checks_impl(database).await }.await;
        self.leave_read(entered).await;
        result
    }

    /// Planner statistics, never a count (see `stats`).
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::stats::RowEstimate>> =
            async { self.row_estimates_impl().await }.await;
        self.leave_read(entered).await;
        result
    }

    /// Comments on views, routines, triggers, sequences, types (see `stats`).
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Vec<dbine_driver::stats::ObjectComment>> =
            async { self.object_comments_impl().await }.await;
        self.leave_read(entered).await;
        result
    }

    /// What depends on the object, from `pg_depend` and `pg_constraint`
    /// filtered by it instead of reading every definition (see
    /// `pg_dependents`).
    async fn dependents(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        let risk = self.at_risk().await?;
        let found;
        let target = if risk {
            found = dbine_driver::DependencyTarget {
                object: self.resolved(&target.object).await?,
                ..target.clone()
            };
            &found
        } else {
            target
        };
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::DependencyReport> =
            async { self.dependents_impl(target, scan).await }.await;
        self.leave_read(entered).await;
        result
    }

    /// What the object uses, from the dependency catalog of each variant
    /// (see `references`).
    async fn references(
        &mut self,
        target: &dbine_driver::DependencyTarget,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::DependencyReport> {
        let risk = self.at_risk().await?;
        let found;
        let target = if risk {
            found = dbine_driver::DependencyTarget {
                object: self.resolved(&target.object).await?,
                ..target.clone()
            };
            &found
        } else {
            target
        };
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::DependencyReport> =
            async { self.references_impl(target, scan).await }.await;
        self.leave_read(entered).await;
        result
    }

    /// The lineage of the whole database from the dependency catalog of
    /// each variant (see `lineage`).
    async fn lineage_graph(
        &mut self,
        database: &str,
        scope: &dbine_driver::dependencies::LineageScope,
        scan: &dbine_driver::DependencyScan,
    ) -> Result<dbine_driver::dependencies::LineageGraph> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<dbine_driver::dependencies::LineageGraph> =
            async { self.lineage_impl(database, scope, scan).await }.await;
        self.leave_read(entered).await;
        result
    }

    /// "Buscar en la base" from the catalog (see `search`).
    async fn search_code(
        &mut self,
        query: &dbine_driver::search::CodeSearch,
    ) -> Result<Option<dbine_driver::search::CodeSearchReport>> {
        let risk = self.at_risk().await?;
        let entered = self.enter_metadata(risk).await?;
        let result: Result<Option<dbine_driver::search::CodeSearchReport>> =
            async { self.search_code_impl(query).await }.await;
        self.leave_read(entered).await;
        result
    }
}

/// Every first column of `rows`, one after the other; `None` when empty.
/// `$1`, `$2`… in `sql` replaced by `params` as string literals (the
/// simple protocol has no bound parameters). `$10` isn't taken for `$1`.
pub(crate) fn inline(v: Variant, sql: &str, params: &[&str]) -> String {
    let mut out = String::with_capacity(sql.len() + 32);
    let mut chars = sql.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '$' {
            let digits: String = sql[i + 1..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            if let Some(p) = digits
                .parse::<usize>()
                .ok()
                .filter(|n| *n >= 1)
                .and_then(|n| params.get(n - 1))
            {
                out.push_str(&lit(v, p));
                for _ in 0..digits.len() {
                    chars.next();
                }
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// A text-protocol cell, `""` when NULL.
fn s_get(r: &SimpleQueryRow, i: usize) -> String {
    r.get(i).unwrap_or_default().to_string()
}

/// A text-protocol boolean (`t` / `true`).
fn s_bool(r: &SimpleQueryRow, i: usize) -> bool {
    matches!(
        r.get(i).map(str::to_ascii_lowercase).as_deref(),
        Some("t" | "true" | "1")
    )
}

/// [`joined`] over text-protocol rows.
fn joined_text(rows: Vec<SimpleQueryRow>) -> Option<String> {
    join_definitions(
        &rows
            .iter()
            .filter_map(|r| r.get(0).map(str::to_string))
            .collect::<Vec<_>>(),
    )
}

fn joined(rows: Vec<tokio_postgres::Row>) -> Result<Option<String>> {
    Ok(join_definitions(
        &rows
            .iter()
            .filter_map(|r| r.try_get::<_, Option<String>>(0).ok().flatten())
            .collect::<Vec<_>>(),
    ))
}

/// Several definitions of one name (overloads, a trigger on several
/// tables) as one script that runs: `pg_get_functiondef` and
/// `pg_get_triggerdef` end without `;`. A single one stays as the server
/// wrote it (a view's ends with `;`), as the per-object scan reads it.
pub(crate) fn join_definitions(parts: &[String]) -> Option<String> {
    match parts {
        [] => None,
        [one] => Some(one.clone()),
        _ => Some(
            parts
                .iter()
                .map(|p| p.trim_end().trim_end_matches(';'))
                .collect::<Vec<_>>()
                .join(";\n\n"),
        ),
    }
}

/// Materialize runs a multi-statement query as one implicit transaction,
/// where DDL isn't allowed ("cannot be run inside a transaction block"):
/// its scripts go one statement at a time (`units`, split with
/// PostgreSQL's lexer). `None`: send the script as is (other engines, a
/// single statement).
fn one_by_one(v: Variant, units: &[ScriptStatement]) -> Option<Vec<String>> {
    (v == Variant::Materialize && units.len() > 1)
        .then(|| units.iter().map(|u| u.text.clone()).collect())
}

const OPEN_TRANSACTION: &str =
    "Hay una transacción abierta en esta sesión: confirmala (COMMIT) o deshacela (ROLLBACK) antes de una lectura protegida.";

/// Why [`Session::run_read_only`] refuses `sql` before sending it, if it
/// does: not exactly one statement, or one whose effects a read-only
/// transaction doesn't hold back or that would change the transaction or
/// the session.
fn read_only_refusal(sql: &str, dialect: &dbine_driver::sql::ScriptDialect) -> Option<String> {
    if sql.contains('\0') {
        return Some("La sentencia contiene un carácter nulo.".into());
    }
    let units = dbine_driver::sql::split_script(sql, dialect);
    match units.len() {
        0 => return Some("No hay ninguna sentencia para ejecutar.".into()),
        1 => {}
        _ => return Some("Una lectura protegida ejecuta una sola sentencia.".into()),
    }
    let head = script::head(&units[0].text);
    let first = head.first().map(String::as_str).unwrap_or("");
    let refused = matches!(
        first,
        "begin"
            | "start"
            | "commit"
            | "end"
            | "rollback"
            | "abort"
            | "savepoint"
            | "release"
            | "prepare"
            | "deallocate"
            | "set"
            | "reset"
            | "discard"
            | "load"
            | "checkpoint"
            | "copy"
    );
    if refused {
        return Some(format!(
            "{} no es una lectura: una lectura protegida no la ejecuta.",
            first.to_ascii_uppercase()
        ));
    }
    let lower = sql.to_ascii_lowercase();
    if let Some(f) = ["dblink", "pg_background"]
        .into_iter()
        .find(|f| lower.contains(f))
    {
        return Some(format!(
            "{f}: abre otra sesión con su propia transacción, que la de solo lectura no protege; una lectura protegida no lo usa."
        ));
    }
    // CockroachDB lets a statement turn the transaction read-write
    // (`set_config('transaction_read_only', 'off', true)`); its own writes
    // still fail, and nothing runs after it, but a read never needs it.
    if lower.contains("set_config") {
        return Some(
            "set_config cambia la configuración de la sesión: una lectura protegida no lo usa."
                .into(),
        );
    }
    None
}

/// Sends `ROLLBACK` without waiting when dropped armed: the read-only
/// transaction ends even if [`Session::run_read_only`] is dropped half-way.
/// Queued after the requests in flight, so it runs once they finish.
struct RollbackOnDrop<'a>(Option<&'a Client>);

impl RollbackOnDrop<'_> {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for RollbackOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.0 {
            // What tokio-postgres's own `Transaction` does when dropped.
            client.__private_api_rollback(None);
        }
    }
}

/// The statement of [`Session::run_read_only`], inside the transaction it
/// opened.
async fn read_only_statement(
    client: &Client,
    notices: &mut mpsc::UnboundedReceiver<DbError>,
    v: Variant,
    statement: &str,
    max_rows: usize,
    out: &mut QueryOutcome,
) -> Result<()> {
    let unconfirmed = |why: String| {
        Error::Unsupported(format!(
            "{} no confirmó una transacción de solo lectura ({why}): la lectura no se ejecutó",
            v.info().name
        ))
    };
    match client
        .simple_query("SELECT current_setting('transaction_read_only')")
        .await
    {
        Ok(msgs) => match first_cell(&msgs) {
            Some(s) if s == "on" => {}
            other => {
                return Err(unconfirmed(format!(
                    "transaction_read_only = {}",
                    other.unwrap_or_default()
                )))
            }
        },
        Err(e) if e.as_db_error().is_some() => return Err(unconfirmed(crate::err(e).to_string())),
        Err(e) => return Err(crate::err(e)),
    }
    let prepared = client
        .prepare(statement)
        .await
        .map_err(|e| script::statement_error(e, statement))?;
    let head = script::head(statement);
    let first = out.results.len();
    // Described already: the result's columns get their types (and the
    // cells their rewriting) as they arrive, for a sink too.
    let shape = match v.has_pg_catalog() {
        true => Some(Shape::of(client, v, prepared.columns()).await),
        false => None,
    };
    let res = run_script(
        client,
        notices,
        statement,
        Some(&head),
        max_rows,
        shape.as_ref(),
        out,
    )
    .await;
    while let Ok(n) = notices.try_recv() {
        script::notice(out, &n);
    }
    if res.is_err() && out.sink.is_none() {
        out.results.truncate(first);
    }
    res
}

/// How a described statement's result comes out: its columns with their
/// types (vector columns marked with their dimension) and the cells
/// rewritten as they arrive: composites as JSON objects, CrateDB's
/// `FLOAT_VECTOR` (sent as `real[]`, `{"1.0","2.5"}`) as JSON arrays.
pub(crate) struct Shape {
    columns: Vec<ResultColumn>,
    rewrite: Vec<(usize, Rewrite)>,
}

enum Rewrite {
    Composite(tokio_postgres::types::Type),
    CrateVector,
}

impl Shape {
    async fn of(client: &Client, v: Variant, described: &[tokio_postgres::Column]) -> Shape {
        let mut columns: Vec<ResultColumn> = described
            .iter()
            .map(|t| {
                let mut c = ResultColumn::new(t.name(), t.type_().name());
                crate::vectors::mark_column(v, &mut c, t.type_().name(), t.type_modifier());
                c
            })
            .collect();
        // Composites as JSON objects for the grid; a sink's run (a database
        // script, an export) keeps PostgreSQL's own text, which an INSERT
        // takes back as it is (issue #240).
        let shape_composites = !dbine_driver::values_whole();
        let mut rewrite: Vec<(usize, Rewrite)> = described
            .iter()
            .enumerate()
            .filter(|(_, c)| shape_composites && crate::composite::has_composite(c.type_(), 0))
            .map(|(i, c)| (i, Rewrite::Composite(c.type_().clone())))
            .collect();
        if v == Variant::CrateDb {
            for (i, dims) in crate_vectors(client, described).await {
                let c = &mut columns[i];
                c.type_name = match dims {
                    Some(d) => format!("float_vector({d})"),
                    None => "float_vector".into(),
                };
                c.vector = Some(dbine_driver::VectorMeta::dense(
                    dims,
                    dbine_driver::VectorElement::F32,
                ));
                rewrite.push((i, Rewrite::CrateVector));
            }
        }
        Shape { columns, rewrite }
    }

    /// The columns of a result with `names` (as the server sent them), when
    /// they are the described ones.
    fn columns_for(&self, names: &[ResultColumn]) -> Option<Vec<ResultColumn>> {
        (names.len() == self.columns.len()).then(|| {
            names
                .iter()
                .zip(&self.columns)
                .map(|(n, c)| ResultColumn {
                    name: n.name.clone(),
                    ..c.clone()
                })
                .collect()
        })
    }

    fn rewrite_row(&self, row: &mut [serde_json::Value]) {
        for (i, how) in &self.rewrite {
            let Some(serde_json::Value::String(text)) = row.get(*i) else {
                continue;
            };
            let json = match how {
                Rewrite::Composite(ty) => crate::composite::render(text, ty),
                Rewrite::CrateVector => crate::vectors::crate_text(text),
            };
            if let Some(json) = json {
                row[*i] = serde_json::Value::String(json);
            }
        }
    }

    /// A result that came without it (kept in memory): its columns' types
    /// and its cells rewritten.
    fn apply(&self, r: &mut StatementResult) {
        let Some(columns) = self.columns_for(&r.columns) else {
            return;
        };
        r.columns = columns;
        for row in &mut r.rows {
            self.rewrite_row(row);
        }
    }
}

/// RisingWave's vector columns of a `SELECT` over tables (one, a join, a
/// `FROM` list; [`crate::vectors::read_tables`]): a result column named
/// as a `vector(n)` column of the tables read, and as no column of
/// another type there, whose cells read as vectors of that dimension,
/// gets its metadata. A computed or renamed vector stays unmarked:
/// RisingWave can't describe the statement, and the simple protocol's
/// column types don't reach DBine.
async fn rw_vectors(client: &Client, sql: &str, r: &mut StatementResult) {
    let tables = crate::vectors::read_tables(sql);
    if tables.is_empty() {
        return;
    }
    let v = Variant::RisingWave;
    let read = tables
        .iter()
        .map(|(schema, table)| {
            let schema = schema
                .as_deref()
                .map_or_else(|| "current_schema()".to_string(), |s| lit(v, s));
            format!(
                "(table_schema = {schema} AND table_name = {})",
                lit(v, table)
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    let names = r
        .columns
        .iter()
        .map(|c| lit(v, &c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let q = format!(
        "SELECT column_name, data_type FROM information_schema.columns
         WHERE ({read}) AND column_name IN ({names})"
    );
    let rows = match client.simple_query(&q).await {
        Ok(m) => rows(m),
        Err(e) => {
            tracing::debug!("risingwave: vector columns unknown: {e}");
            return;
        }
    };
    // Each name's types among the tables read.
    let mut types: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for row in rows {
        if let (Some(name), Some(ty)) = (row.get(0), row.get(1)) {
            types
                .entry(name.to_string())
                .or_default()
                .push(ty.to_string());
        }
    }
    for i in 0..r.columns.len() {
        let Some(tys) = types.get(&r.columns[i].name) else {
            continue;
        };
        let Some(ty) = tys.first().filter(|t| tys.iter().all(|x| x == *t)) else {
            continue;
        };
        let Some(meta) = crate::vectors::meta_of_type(v, ty) else {
            continue;
        };
        let cells_are_vectors = r.rows.iter().all(|row| match row.get(i) {
            Some(serde_json::Value::String(s)) => dbine_driver::vector::parse(s)
                .is_some_and(|x| meta.dims.is_none_or(|n| x.len() == n as usize)),
            Some(serde_json::Value::Null) | None => true,
            _ => false,
        });
        if cells_are_vectors {
            r.columns[i].type_name = ty.to_string();
            r.columns[i].vector = Some(meta);
        }
    }
}

/// CrateDB sends a `FLOAT_VECTOR` as `real[]` (`{"1.0","2.5"}`): the
/// described columns that are vectors of a table there (by the table and
/// column the statement described), with their dimension.
async fn crate_vectors(
    client: &Client,
    described: &[tokio_postgres::Column],
) -> Vec<(usize, Option<u32>)> {
    // (result position, table oid, column number)
    let wanted: Vec<(usize, u32, i16)> = described
        .iter()
        .enumerate()
        .filter(|(_, c)| c.type_().oid() == 1021)
        .filter_map(|(i, c)| Some((i, c.table_oid()?, c.column_id()?)))
        .filter(|(_, t, n)| *t != 0 && *n > 0)
        .collect();
    if wanted.is_empty() {
        return Vec::new();
    }
    let mut tables: Vec<u32> = wanted.iter().map(|w| w.1).collect();
    tables.sort_unstable();
    tables.dedup();
    let list = tables
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT c.oid, col.ordinal_position, col.character_maximum_length
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         JOIN information_schema.columns col ON col.table_schema = n.nspname AND col.table_name = c.relname
         WHERE c.oid IN ({list}) AND col.data_type = 'float_vector'"
    );
    let rows = match client.simple_query(&sql).await {
        Ok(m) => crate::catalog::rows(m),
        Err(e) => {
            tracing::debug!("cratedb: vector columns unknown: {e}");
            return Vec::new();
        }
    };
    let found: Vec<(u32, i64, Option<u32>)> = rows
        .iter()
        .filter_map(|row| {
            Some((
                row.get(0)?.parse().ok()?,
                row.get(1)?.parse().ok()?,
                row.get(2).and_then(|d| d.parse().ok()),
            ))
        })
        .collect();
    wanted
        .into_iter()
        .filter_map(|(i, table, col)| {
            found
                .iter()
                .find(|(t, n, _)| *t == table && *n == i64::from(col))
                .map(|(_, _, dims)| (i, *dims))
        })
        .collect()
}

/// Run `sql` as one simple query. Notices go to `out` as they arrive, in
/// order with the results. `head`: the words of a single statement, to tag
/// its result like psql ("INSERT 0 3", "CREATE TABLE"); without it (a
/// text of several statements) each completion counts affected rows.
async fn run_script(
    client: &Client,
    notices: &mut mpsc::UnboundedReceiver<DbError>,
    sql: &str,
    head: Option<&[String]>,
    max_rows: usize,
    shape: Option<&Shape>,
    out: &mut QueryOutcome,
) -> Result<()> {
    let mut done = 0;
    run_script_counted(client, notices, sql, head, max_rows, shape, out, &mut done).await
}

/// [`run_script`], counting in `done` the statements of `sql` that
/// completed (even when a later one fails).
#[allow(clippy::too_many_arguments)]
async fn run_script_counted(
    client: &Client,
    notices: &mut mpsc::UnboundedReceiver<DbError>,
    sql: &str,
    head: Option<&[String]>,
    max_rows: usize,
    shape: Option<&Shape>,
    out: &mut QueryOutcome,
    done: &mut usize,
) -> Result<()> {
    let verb = head.map(|h| script::verb(sql, h));
    let first = out.results.len();
    let stream = client
        .simple_query_raw(sql)
        .await
        .map_err(|e| script::statement_error(e, sql))?;
    pin_mut!(stream);
    // Whether the statement in progress returned a row description.
    let mut has_rows = false;
    // `shape`, while it is the one of the result in progress.
    let mut shaping: Option<&Shape> = None;
    loop {
        // A long statement's notices (RAISE in a loop) show while it runs.
        let msg = tokio::select! {
            biased;
            Some(n) = notices.recv() => {
                script::notice(out, &n);
                continue;
            }
            msg = stream.next() => msg,
        };
        let Some(msg) = msg else { break };
        while let Ok(n) = notices.try_recv() {
            script::notice(out, &n);
        }
        match msg.map_err(|e| script::statement_error(e, sql))? {
            SimpleQueryMessage::RowDescription(cols) => {
                has_rows = true;
                let columns: Vec<ResultColumn> = cols
                    .iter()
                    .map(|c| ResultColumn::new(c.name(), ""))
                    .collect();
                // The described statement's result: the first one.
                let described = shape
                    .filter(|_| out.results.len() == first)
                    .and_then(|s| Some((s, s.columns_for(&columns)?)));
                shaping = described.as_ref().map(|(s, _)| *s);
                out.begin_result(match described {
                    Some((_, typed)) => typed,
                    None => columns,
                });
            }
            SimpleQueryMessage::Row(_) if !out.wants_row(max_rows) => {
                // Past the cap: counted, never converted.
                out.count_row();
            }
            SimpleQueryMessage::Row(row) => {
                let mut cells: Vec<serde_json::Value> = (0..row.len())
                    .map(|i| row.get(i).map_or(serde_json::Value::Null, Into::into))
                    .collect();
                if let Some(s) = shaping {
                    s.rewrite_row(&mut cells);
                }
                out.push_row(cells, max_rows);
            }
            SimpleQueryMessage::CommandComplete(n) => {
                match (head, verb.as_deref()) {
                    (Some(h), Some(v)) => {
                        let tag = script::tag(h, v, n);
                        if has_rows {
                            if let Some(r) = out.results.last_mut() {
                                r.tag = tag;
                            }
                        } else {
                            out.results.push(StatementResult {
                                rows_affected: script::affected(v, n),
                                tag,
                                ..Default::default()
                            });
                        }
                    }
                    _ if !has_rows => out.push_affected(n),
                    _ => {}
                }
                has_rows = false;
                shaping = None;
                *done += 1;
            }
            _ => {}
        }
    }
    Ok(())
}

/// How a capped read ([`crate::cap`]) ended.
enum Capped {
    /// Its result, and whether the session is as the run found it (the
    /// read-only transaction ended, or the user's one back to before the
    /// cursor); false when undoing a failure failed too.
    Done(Result<()>, bool),
    /// The wrapping failed and was undone: run the statement the plain way.
    Plain,
}

/// Run `w`, the statement `sql` (at byte `start` of it) as a cursor that
/// stops at row `max_rows + 1`, and end it: committed, released, or undone
/// on an error or a cancel.
#[allow(clippy::too_many_arguments)]
async fn run_capped(
    client: &Client,
    notices: &mut mpsc::UnboundedReceiver<DbError>,
    w: &crate::cap::Wrapped,
    c: crate::cap::Cursor,
    sql: &str,
    start: usize,
    head: &[String],
    verb: &str,
    max_rows: usize,
    out: &mut QueryOutcome,
) -> Capped {
    let guard = crate::cap::UndoOnDrop::new(client, w.in_tx);
    let mut old = None;
    out.stop_at_cap = true;
    let res = read_capped(client, notices, w, head, verb, max_rows, &mut old, out).await;
    out.stop_at_cap = false;
    while let Ok(n) = notices.try_recv() {
        script::notice(out, &n);
    }
    // Sent at once on the first poll below: a drop from here on leaves it
    // to finish on the server.
    guard.disarm();
    match res {
        Ok(()) if w.in_tx => match client
            .batch_execute(&crate::cap::release(old.as_deref()))
            .await
        {
            Ok(()) => Capped::Done(Ok(()), true),
            Err(e) => Capped::Done(Err(crate::err(e)), false),
        },
        Ok(()) => Capped::Done(Ok(()), true),
        Err(e) => {
            let undone = client
                .batch_execute(&crate::cap::undo(w.in_tx))
                .await
                .is_ok();
            while notices.try_recv().is_ok() {}
            match crate::cap::failure(e, w, c, sql, start) {
                crate::cap::Failure::Plain(_) if undone => Capped::Plain,
                crate::cap::Failure::Plain(e) | crate::cap::Failure::Report(e) => {
                    Capped::Done(Err(e), undone)
                }
            }
        }
    }
}

/// The messages of a capped read: the rows of its `FETCH` (the result),
/// and the planner setting it read (`old`, in a transaction).
#[allow(clippy::too_many_arguments)]
async fn read_capped(
    client: &Client,
    notices: &mut mpsc::UnboundedReceiver<DbError>,
    w: &crate::cap::Wrapped,
    head: &[String],
    verb: &str,
    max_rows: usize,
    old: &mut Option<String>,
    out: &mut QueryOutcome,
) -> std::result::Result<(), tokio_postgres::Error> {
    let stream = client.simple_query_raw(&w.text).await?;
    pin_mut!(stream);
    // Statements of `w.text` completed.
    let mut done = 0;
    loop {
        let msg = tokio::select! {
            biased;
            Some(n) = notices.recv() => {
                script::notice(out, &n);
                continue;
            }
            msg = stream.next() => msg,
        };
        let Some(msg) = msg else { break };
        while let Ok(n) = notices.try_recv() {
            script::notice(out, &n);
        }
        match msg? {
            SimpleQueryMessage::RowDescription(cols) if done == w.fetch => {
                out.begin_result(
                    cols.iter()
                        .map(|c| ResultColumn::new(c.name(), ""))
                        .collect(),
                );
            }
            // The FETCH sends at most the cap and one more row, which
            // `count_row` takes as the end.
            SimpleQueryMessage::Row(_) if done == w.fetch && !out.wants_row(max_rows) => {
                out.count_row();
            }
            SimpleQueryMessage::Row(row) if done == w.fetch => {
                let cells = (0..row.len())
                    .map(|i| row.get(i).map_or(serde_json::Value::Null, Into::into))
                    .collect();
                out.push_row(cells, max_rows);
            }
            SimpleQueryMessage::Row(row) if Some(done) == w.setting => {
                *old = row.get(0).map(str::to_string);
            }
            SimpleQueryMessage::CommandComplete(_) => {
                if done == w.fetch {
                    if let Some(r) = out.results.last_mut() {
                        // psql's "SELECT n" only for a whole result.
                        if r.total_exact {
                            r.tag = script::tag(head, verb, r.total_rows);
                        }
                    }
                }
                done += 1;
            }
            _ => {}
        }
    }
    Ok(())
}

/// An error of one of `units` (relative to its text), moved to where that
/// unit is in the text they came from.
fn moved_error(e: Error, unit: &ScriptStatement) -> Error {
    let Error::Statement(mut se) = e else {
        return e;
    };
    let inner = se.offset.unwrap_or(0).min(unit.text.len());
    se.offset = Some(unit.start + inner);
    se.line = Some(unit.line + se.line.map_or(0, |l| l.saturating_sub(1)));
    Error::Statement(se)
}

/// An error of a text of several statements sent whole, placed on the
/// statement that failed: the one after the `done` that completed. One
/// the server placed itself (a position in the text) stays.
fn placed_error(e: Error, units: &[ScriptStatement], done: usize) -> Error {
    match e {
        Error::Statement(se) if se.offset.is_none() => match units.get(done) {
            Some(u) => Error::Statement(Box::new(ScriptError {
                offset: Some(u.start),
                line: Some(u.line),
                ..*se
            })),
            None => Error::Statement(se),
        },
        e => e,
    }
}

impl PgSession {
    /// [`Session::execute`] without the follow-up of a statement that may
    /// change how strings read ([`PgSession::read_string_mode`]).
    async fn execute_text(
        &mut self,
        sql: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // Only a single read stops at the cap (`run_statement`); every
        // other run reads whole, counting past the cap without converting.
        let arm = std::mem::take(&mut out.stop_at_cap);
        let res = self.execute_text_armed(sql, arm, max_rows, out).await;
        out.stop_at_cap = arm;
        res
    }

    async fn execute_text_armed(
        &mut self,
        sql: &str,
        arm: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        // The user's own statements run with the session's path.
        let _ = self.unshield().await;
        // Notices of earlier requests (catalog reads, the state probe).
        while self.notices.try_recv().is_ok() {}
        let (clean, commands) = script::client_commands(sql);
        for c in &commands {
            match c {
                script::ClientCommand::Echo(text) => out.info(text.clone()),
                script::ClientCommand::Ignored(cmd) => {
                    out.warning(format!("Metacomando de psql ignorado: {cmd} (DBine ejecuta solo SQL)"))
                }
                script::ClientCommand::CopyData => {
                    out.warning("Se omitieron los datos de COPY … FROM stdin: DBine no los envía (usá Importar datos).")
                }
                script::ClientCommand::Silent => {}
                script::ClientCommand::Connect(db) => {
                    // The rest of the script would run on the wrong database.
                    return Err(Error::Statement(Box::new(
                        ScriptError::new(format!(
                            "\\connect {db}: DBine no cambia de base dentro de una sesión de PostgreSQL. \
                             Abrí esa base en otra pestaña y ejecutá allí el resto del script."
                        ))
                        .fatal(),
                    )));
                }
            }
        }
        let sql = clean.as_str();
        let units = dbine_driver::sql::split_script(sql, &self.dialect());
        if units.is_empty() && !commands.is_empty() {
            return Ok(());
        }
        if let Some(u) = units
            .iter()
            .find(|u| script::copy_from_stdin(&u.text, &script::head(&u.text)))
        {
            return Err(Error::Statement(Box::new(ScriptError::new(format!(
                "{}: COPY … FROM STDIN lee los datos desde psql y el editor no los envía. \
                 Usá Importar datos, o COPY … FROM 'archivo' en el servidor.",
                plan::short(&u.text)
            )))));
        }
        if units.len() != 1 {
            // An error says which statement failed, in `sql` (issue #346).
            let res = match one_by_one(self.variant, &units) {
                Some(stmts) => {
                    let mut res = Ok(());
                    for (stmt, unit) in stmts.iter().zip(&units) {
                        res = run_script(
                            &self.client,
                            &mut self.notices,
                            stmt,
                            None,
                            max_rows,
                            None,
                            out,
                        )
                        .await
                        .map_err(|e| moved_error(e, unit));
                        if res.is_err() {
                            break;
                        }
                    }
                    res
                }
                None => {
                    let mut done = 0;
                    run_script_counted(
                        &self.client,
                        &mut self.notices,
                        sql,
                        None,
                        max_rows,
                        None,
                        out,
                        &mut done,
                    )
                    .await
                    .map_err(|e| placed_error(e, &units, done))
                }
            };
            self.drain_notices(out);
            if units
                .iter()
                .any(|u| script::controls_transaction(&script::head(&u.text)))
            {
                self.tx_unsure = true;
            } else if res.is_err() {
                self.tx = script::next_state(self.variant, self.tx, &[], false);
            }
            return res;
        }
        let head = script::head(&units[0].text);
        let rolls_back = self.tx == TxState::Failed && script::is_commit(&head);
        let first = out.results.len();
        let cap = units.first().filter(|_| arm);
        let res = self.run_statement(sql, cap, max_rows, out).await;
        if res.is_ok() && rolls_back {
            if let Some(r) = out.results[first..].last_mut() {
                r.tag = Some("ROLLBACK".into());
            }
            out.warning("La transacción tenía un error: COMMIT la deshizo (ROLLBACK) y no se confirmó ningún cambio.");
        }
        if res.is_ok() && script::switches_database(&head) {
            self.follow_database(out).await;
        }
        res
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_catalog_read_pins_the_path_and_puts_it_back() {
        let m = pinned(Variant::Postgres, "SELECT 1", "'public'");
        assert_eq!(
            m,
            "SET LOCAL search_path TO pg_catalog, pg_temp;\nSELECT 1\n;\nSELECT pg_catalog.set_config('search_path', 'public', true)"
        );
        assert!(pinned(Variant::OpenGauss, "SELECT 1", "''")
            .starts_with("SET LOCAL search_path TO pg_catalog;"));
        // The unqualified lookup runs by the user's path: exact built-ins only.
        for kind in ["table", "function", "trigger"] {
            let q = visible_schema_sql(kind, "'x'");
            assert!(!q.contains(" = "), "{q}");
            assert!(q.contains("::pg_catalog.name"), "{q}");
        }
    }

    use super::*;

    #[test]
    fn read_only_refuses_what_the_transaction_cant_hold_back() {
        for ok in [
            "SELECT 1",
            "select * from t;",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "SHOW search_path",
            "EXPLAIN SELECT 1",
            "VALUES (1)",
            "TABLE t",
            "SELECT 'a;b'",
        ] {
            assert_eq!(read_only_refusal(ok, &script::DIALECT), None, "{ok}");
        }
        for bad in [
            "",
            "-- nothing",
            "SELECT 1; DELETE FROM t",
            "COMMIT",
            "begin; delete from t",
            "SET TRANSACTION READ WRITE",
            "set session characteristics as transaction read write",
            "RESET ALL",
            "COPY t TO PROGRAM 'id'",
            "copy (select 1) to stdout",
            "/* x */ copy t from '/etc/passwd'",
            "SELECT * FROM dblink('host=x', 'delete from t') AS r(a int)",
            "select \"DBLINK_EXEC\"('x', 'y')",
            "select pg_background_launch('delete from t')",
            "SELECT set_config('transaction_read_only', 'off', true)",
            "PREPARE p AS SELECT 1",
            "DEALLOCATE ALL",
            "DISCARD PLANS",
            "LOAD 'x'",
            "SELECT 1\0",
        ] {
            assert!(read_only_refusal(bad, &script::DIALECT).is_some(), "{bad}");
        }
    }

    #[test]
    fn variants_that_enforce_read_only() {
        let on: Vec<_> = Variant::ALL
            .into_iter()
            .filter(|v| v.enforces_read_only())
            .collect();
        for v in [
            Variant::Edb,
            Variant::Kingbase,
            Variant::OpenGauss,
            Variant::Denodo,
            Variant::RisingWave,
            Variant::Materialize,
            Variant::CrateDb,
            Variant::H2,
        ] {
            assert!(!on.contains(&v), "{v:?}");
        }
        assert!(on.contains(&Variant::Postgres) && on.contains(&Variant::Cockroach));
    }

    #[test]
    fn parameters_are_inlined_as_literals() {
        assert_eq!(
            inline(
                Variant::Postgres,
                "WHERE n = $1::text AND r = $2::text OR $1::text = ''",
                &["pub'lic", "t"]
            ),
            "WHERE n = E'pub''lic'::text AND r = E't'::text OR E'pub''lic'::text = ''"
        );
        // `$10` is not `$1` followed by 0, and unknown or dollar-quoted text stays.
        assert_eq!(
            inline(Variant::Postgres, "$10 $3 $$x$$", &["a"]),
            "$10 $3 $$x$$"
        );
        assert_eq!(inline(Variant::Redshift, "$1", &["a\\b"]), "'a\\\\b'");
    }

    /// A described result's shape: the server's column names with the
    /// described types and vectors, and CrateDB's `real[]` vector cells as
    /// JSON arrays, the same whether rows stream to a sink or stay in
    /// memory.
    #[test]
    fn a_shape_types_columns_and_rewrites_cells() {
        let meta = dbine_driver::VectorMeta::dense(Some(2), dbine_driver::VectorElement::F32);
        let shape = Shape {
            columns: vec![
                ResultColumn::new("?column?", "int4"),
                ResultColumn::new("v", "float_vector(2)").with_vector(meta.clone()),
            ],
            rewrite: vec![(1, Rewrite::CrateVector)],
        };
        let sent = vec![ResultColumn::new("id", ""), ResultColumn::new("v", "")];
        let cols = shape.columns_for(&sent).unwrap();
        assert_eq!(cols[0].name, "id");
        assert_eq!(cols[0].type_name, "int4");
        assert_eq!(cols[1].vector, Some(meta));
        assert!(shape.columns_for(&sent[..1]).is_none());
        let mut row = vec![
            serde_json::json!("1"),
            serde_json::json!("{\"1.0\",\"2.5\"}"),
        ];
        shape.rewrite_row(&mut row);
        assert_eq!(row[1], serde_json::json!("[1,2.5]"));
        let mut r = StatementResult {
            columns: sent,
            rows: vec![vec![serde_json::json!("1"), serde_json::json!("{1,-0.5}")]],
            ..Default::default()
        };
        shape.apply(&mut r);
        assert_eq!(r.columns[1].type_name, "float_vector(2)");
        assert_eq!(r.rows[0][1], serde_json::json!("[1,-0.5]"));
    }

    #[test]
    fn only_materialize_scripts_go_one_by_one() {
        let units = |s: &str| dbine_driver::sql::split_script(s, &script::DIALECT);
        let script = units("CREATE SCHEMA s;\nGRANT USAGE ON SCHEMA s TO a;");
        assert_eq!(one_by_one(Variant::Materialize, &script).unwrap().len(), 2);
        assert!(one_by_one(Variant::Postgres, &script).is_none());
        assert!(one_by_one(Variant::Materialize, &units("SELECT 1;")).is_none());
        // Dollar quotes stay whole.
        assert_eq!(
            one_by_one(Variant::Materialize, &units("SELECT $$a;b$$; SELECT 2")).unwrap(),
            ["SELECT $$a;b$$", "SELECT 2"]
        );
    }
}
