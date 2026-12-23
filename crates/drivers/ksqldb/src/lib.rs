//! ksqlDB through its REST API (8088). Statements go to `/ksql`, one per
//! request; `SELECT`s go to `/query-stream` (newline-delimited rows) and
//! `PRINT` to `/query`. Push queries (`EMIT CHANGES`) never end on their own:
//! they stop at `max_rows` or after a time cap, and the connection is closed.
//!
//! The REST API is stateless: `SET` / `UNSET` of properties are kept here
//! and sent with every request, as the ksqlDB CLI does.

use async_trait::async_trait;
use dbine_driver::sql::{
    quote_ident, split_script, split_statements, Quote, ScriptDialect, ScriptMode, StatementKind,
};
use dbine_driver::{
    json_f64, json_i64, kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate,
    DbObject, DdlParts, DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind,
    Language, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ResultColumn, RowChange,
    ScriptError, Session, TableSchema, TlsLevel, TlsSupport,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

mod ddl;
mod functions;
mod jobs;
mod monitor;
mod plan;
mod processes;
mod scheduler;
mod settings;
mod steps;
mod sync;
#[path = "../../influxdb/src/tls_http.rs"]
mod tls_http;
mod transfer;

const KSQL_JSON: &str = "application/vnd.ksql.v1+json";
const DELIMITED: &str = "application/vnd.ksqlapi.delimited.v1";
/// The processing-log stream ksqlDB creates for itself.
const PROCESSING_LOG: &str = "KSQL_PROCESSING_LOG";

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(KsqlDriver { info: info() })]
}

fn info() -> DriverInfo {
    DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "ksqldb",
        name: "ksqlDB",
        family: Family::Streaming,
        language: Language::Sql,
        dialect: "ksql",
        default_port: 8088,
        fields: vec![
            Field::host(),
            Field::port().placeholder("8088"),
            Field::username(),
            Field::password(),
            // The Java client's ClientOptions (setUseTls, setVerifyHost,
            // setTrustStore); skipping the check has no name of its own
            // (curl's `insecure`).
            Field::tls_switch(
                "useTls",
                "useTls",
                TlsLevel::VerifyFull,
                TlsLevel::Off,
                true,
                ["false", "false", "true", "true"],
            )
            .help("Cifra la conexión con TLS y verifica el certificado del servidor."),
            Field::tls_insecure(["false", "true", "false", "true"]),
            Field::tls_skip_hostname(
                "verifyHost",
                "verifyHost",
                true,
                ["true", "true", "true", "true"],
            )
            .help("Comprueba que el nombre del servidor figure en su certificado."),
            Field::tls_ca_file("trustStore", "trustStore")
                .help("Opcional: la CA que firmó el certificado del servidor, en PEM."),
            Field::new(
                "push_timeout",
                "Límite de las consultas push (s)",
                FieldKind::Number,
            )
            .default_value("10")
            .help(
                "Una consulta EMIT CHANGES se corta al llegar al máximo de filas o a este tiempo.",
            )
            .advanced(),
            Field::read_only(),
        ],
        databases_label: "",
        has_schemas: false,
        object_kinds: vec![
            ObjectKindInfo::new(kinds::STREAM, "Streams", true, true, true),
            ObjectKindInfo::tables(),
            ObjectKindInfo::new(kinds::TOPIC, "Topics", false, true, false),
        ],
    }
}

/// How the editor splits a ksqlDB script (also `execute`'s split).
fn dialect() -> ScriptDialect {
    ScriptDialect {
        compound_blocks: false,
        ..ScriptDialect::generic()
    }
}

pub struct KsqlDriver {
    info: DriverInfo,
}

#[async_trait]
impl Driver for KsqlDriver {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    fn supports_explain(&self) -> bool {
        true
    }

    /// One statement per `/ksql` or `/query-stream` request; the session's
    /// `SET` properties live in the session. As the ksql CLI's `RUN
    /// SCRIPT`, a failure stops the script unless the tab says otherwise.
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::PerStatement
    }

    /// No `BEGIN … END` bodies in ksqlDB.
    fn script_dialect(&self) -> ScriptDialect {
        dialect()
    }

    /// `/inserts-stream` (see `transfer.rs`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// A stream only takes new events; a table updates by key.
    fn append_only(&self) -> dbine_driver::AppendOnly {
        dbine_driver::AppendOnly::ExceptTables
    }

    /// ksqlDB is a single namespace (no databases to create or drop) and
    /// has no foreign keys. Its running queries are listed and terminated
    /// (see [`processes`]); there are no client sessions to end.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            monitor: true,
            processes: true,
            cancel_query: true,
            jobs: true,
            scheduler: true,
            server_settings: true,
            ..Capabilities::default()
        }
    }

    /// `ALTER SYSTEM` (see [`settings`]).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(changes)
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        ddl::templates()
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::table_ddl(table, parts)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<Value>],
    ) -> Result<String> {
        if target.kind == kinds::TOPIC {
            return Err(Error::Unsupported(
                "ksqlDB no inserta en topics: hay que hacerlo en un stream".into(),
            ));
        }
        Ok(ddl::insert_script(&target.name, columns, rows))
    }

    fn update_script(&self, target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
        ddl::update_script(&target.kind, &target.name, changes)
    }

    /// ksqlDB has no DELETE: a table row goes away with a tombstone (a
    /// null-valued record for its key) written to the Kafka topic, which no
    /// statement can produce, and streams are append-only.
    fn delete_script(&self, _target: &ObjectRef, _keys: &[Vec<(String, Value)>]) -> Result<String> {
        Err(Error::Unsupported(
            "ksqlDB no tiene DELETE: una fila de una tabla se borra con un tombstone (un registro con valor nulo para su clave) escrito directamente en el topic de Kafka, y los streams solo admiten agregar eventos".into(),
        ))
    }

    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        ddl::filtered_browse(browse, filters)
    }

    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        ddl::sorted_browse(query, sort)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let scheme = if tls_http::https(cfg, &self.info.fields) {
            "https"
        } else {
            "http"
        };
        let host = if cfg.host.trim().is_empty() {
            "localhost"
        } else {
            cfg.host.trim()
        };
        let (base, http, pin) = tls_http::client(
            cfg,
            &self.info.fields,
            format!("{scheme}://{host}:{}", cfg.port_or(8088)),
            reqwest::Client::builder().connect_timeout(Duration::from_secs(15)),
        )?;
        let mut s = KsqlSession {
            tls_pin: None,
            conn: Arc::new(Conn {
                http,
                base,
                user: cfg.username.clone().filter(|u| !u.is_empty()),
                password: cfg.password.clone(),
            }),
            properties: BTreeMap::new(),
            push_timeout: Duration::from_secs(
                cfg.option("push_timeout")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(10),
            ),
            in_flight: Arc::new(InFlight::default()),
            rt: tokio::runtime::Handle::current(),
        };
        // /info doesn't check credentials; a harmless statement does.
        tokio::time::timeout(Duration::from_secs(20), s.ksql("SHOW PROPERTIES;"))
            .await
            .map_err(|_| Error::Connect("tiempo de espera agotado".into()))?
            .map_err(|e| pin.explain(e))?;
        s.tls_pin = pin.seen();
        Ok(Box::new(s))
    }
}

struct Conn {
    http: reqwest::Client,
    base: String,
    user: Option<String>,
    password: Option<String>,
}

impl Conn {
    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.auth(self.http.post(format!("{}{path}", self.base)))
    }

    fn auth(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.user {
            Some(u) => rb.basic_auth(u, self.password.as_deref()),
            None => rb,
        }
    }
}

#[derive(Default)]
struct InFlight {
    query_id: Mutex<Option<String>>,
    cancelled: AtomicBool,
    notify: Notify,
}

pub struct KsqlSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    conn: Arc<Conn>,
    /// Streams properties set with `SET` (e.g. `auto.offset.reset`).
    properties: BTreeMap<String, String>,
    push_timeout: Duration,
    in_flight: Arc<InFlight>,
    rt: tokio::runtime::Handle,
}

fn http_error(e: reqwest::Error) -> Error {
    if e.is_connect() || e.is_timeout() {
        tls_http::connect_error(&e, |e| e)
    } else {
        Error::Query(e.to_string())
    }
}

/// A non-2xx answer: `{"@type": "statement_error", "error_code": …,
/// "message": …}`; the error carries ksqlDB's code.
async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text = resp.text().await.unwrap_or_default();
    let v = serde_json::from_str::<Value>(&text).ok();
    let msg = v
        .as_ref()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| {
            if text.trim().is_empty() {
                format!("HTTP {status}")
            } else {
                text.trim().to_string()
            }
        });
    Err(match status.as_u16() {
        401 | 403 => Error::AuthFailed(msg),
        _ => coded(msg, v.as_ref()),
    })
}

/// A statement error with ksqlDB's `error_code`, when the reply has one.
fn coded(msg: String, reply: Option<&Value>) -> Error {
    match reply
        .and_then(|v| v.get("error_code"))
        .filter(|c| !c.is_null())
        .map(text)
    {
        Some(code) => Error::Statement(Box::new(ScriptError::new(msg).with_code(code))),
        None => Error::Query(msg),
    }
}

/// What kind of request a statement needs.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    Query { push: bool },
    Print,
    Set(String, String),
    Unset(String),
    Ksql,
}

fn words(stmt: &str) -> Vec<String> {
    stmt.split_whitespace()
        .map(|w| w.to_ascii_uppercase())
        .collect()
}

/// `'text'` → `text`.
fn unquote(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .map_or_else(|| s.to_string(), |s| s.replace("''", "'"))
}

/// Statements `EXPLAIN` takes: queries and the ones that start a
/// persistent query (`CREATE … AS SELECT`, `INSERT INTO … SELECT`).
fn explainable(stmt: &str) -> bool {
    let w = words(stmt);
    match w.first().map(String::as_str) {
        Some("SELECT") => true,
        Some("CREATE" | "INSERT") => w.iter().any(|x| x == "SELECT"),
        _ => false,
    }
}

/// A statement cut for a message.
fn short(stmt: &str) -> String {
    let one = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(60).collect::<String>())
    } else {
        one
    }
}

fn route(stmt: &str) -> Route {
    let w = words(stmt);
    match w.first().map(String::as_str) {
        Some("SELECT") => Route::Query {
            push: w.windows(2).any(|p| p[0] == "EMIT" && p[1] == "CHANGES"),
        },
        Some("PRINT") => Route::Print,
        Some("SET") => {
            let rest = stmt.trim()[3..].trim();
            match rest.split_once('=') {
                Some((k, v)) => Route::Set(unquote(k), unquote(v)),
                None => Route::Ksql,
            }
        }
        Some("UNSET") => Route::Unset(unquote(stmt.trim()[5..].trim())),
        _ => Route::Ksql,
    }
}

impl KsqlSession {
    fn props(&self) -> Value {
        let mut p: Map<String, Value> = self
            .properties
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        // Show what the stream already holds unless told otherwise.
        p.entry("auto.offset.reset")
            .or_insert_with(|| "earliest".into());
        Value::Object(p)
    }

    /// One statement through `/ksql`: its entities.
    async fn ksql(&mut self, stmt: &str) -> Result<Vec<Value>> {
        let body = json!({ "ksql": format!("{};", stmt.trim().trim_end_matches(';')), "streamsProperties": self.props() });
        let resp = self
            .conn
            .post("/ksql")
            .header("Content-Type", KSQL_JSON)
            .header("Accept", KSQL_JSON)
            .body(body.to_string())
            .send()
            .await
            .map_err(http_error)?;
        let v: Value = check(resp).await?.json().await.map_err(Error::query)?;
        Ok(match v {
            Value::Array(a) => a,
            v => vec![v],
        })
    }

    /// One editor statement into `out`.
    async fn statement(
        &mut self,
        stmt: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        match route(stmt) {
            Route::Query { push: true } | Route::Print if max_rows == 0 && out.sink.is_none() => {
                // The count on click: a push query (and PRINT) never ends,
                // so it's never counted; nothing runs.
                out.begin_result(Vec::new());
                cut_short(out);
            }
            Route::Query { push } => self.query(stmt, push, max_rows, out).await?,
            Route::Print => self.print(stmt, max_rows, out).await?,
            Route::Set(k, v) => {
                out.info(format!("Propiedad '{k}' = '{v}'"));
                self.properties.insert(k, v);
                out.push_affected(0);
            }
            Route::Unset(k) => {
                out.info(format!("Propiedad '{k}' quitada"));
                self.properties.remove(&k);
                out.push_affected(0);
            }
            Route::Ksql => {
                let ents = self.ksql(stmt).await?;
                apply_entities(ents, stmt, max_rows, out);
            }
        }
        Ok(())
    }

    /// One `DESCRIBE`'s source description.
    async fn describe(&mut self, name: &str) -> Result<Value> {
        let ents = self
            .ksql(&format!("DESCRIBE {}", quote_ident(Quote::Backtick, name)))
            .await?;
        ents.into_iter()
            .find_map(|e| e.get("sourceDescription").cloned())
            .ok_or_else(|| Error::Query(format!("no se pudo describir {name}")))
    }

    fn begin(&self) {
        self.in_flight.cancelled.store(false, Ordering::SeqCst);
    }

    /// A `SELECT` through `/query-stream`.
    async fn query(
        &mut self,
        stmt: &str,
        push: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        self.begin();
        let body = json!({ "sql": format!("{};", stmt.trim().trim_end_matches(';')), "properties": self.props() });
        let resp = self
            .conn
            .post("/query-stream")
            .header("Content-Type", "application/json")
            .header("Accept", DELIMITED)
            .body(body.to_string())
            .send()
            .await
            .map_err(http_error)?;
        let mut lines = Lines::new(check(resp).await?);
        let deadline = push.then(|| Instant::now() + self.push_timeout);
        let mut header = true;
        let res = loop {
            let line = match self.next_line(&mut lines, deadline).await {
                Ok(Some(l)) => l,
                Ok(None) => break Ok(()),
                Err(Stop::Timeout) => {
                    out.info(format!(
                        "La consulta push se detuvo a los {} s.",
                        self.push_timeout.as_secs()
                    ));
                    // It would have gone on: not its whole result.
                    if !header {
                        cut_short(out);
                    }
                    break Ok(());
                }
                Err(Stop::Cancelled) => break Err(Error::Cancelled),
                Err(Stop::Failed(e)) => break Err(e),
            };
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => break Err(Error::Query(line)),
            };
            if header {
                header = false;
                if let Some(id) = v.get("queryId").and_then(Value::as_str) {
                    *self
                        .in_flight
                        .query_id
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(id.to_string());
                }
                let names = v
                    .get("columnNames")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let types = v
                    .get("columnTypes")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                out.begin_result(
                    names
                        .iter()
                        .enumerate()
                        .map(|(i, n)| ResultColumn {
                            name: n.as_str().unwrap_or_default().to_string(),
                            type_name: types
                                .get(i)
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            vector: None,
                        })
                        .collect(),
                );
                continue;
            }
            match v {
                Value::Array(cells) => {
                    out.push_row(cells.into_iter().map(cell).collect(), max_rows);
                    let r = out.results.last_mut().expect("a result set");
                    if push && r.rows.len() >= max_rows {
                        // More would come: stop here.
                        cut_short(out);
                        break Ok(());
                    }
                }
                Value::Object(ref o)
                    if o.contains_key("message") || o.contains_key("errorMessage") =>
                {
                    let msg = o
                        .get("message")
                        .or(o.get("errorMessage"))
                        .map(text)
                        .unwrap_or_default();
                    break Err(coded(msg, Some(&v)));
                }
                // Final messages ("Limit Reached", "Query Completed"…).
                Value::Object(o) => {
                    if let Some(m) = o.get("finalMessage").and_then(Value::as_str) {
                        out.info(m.to_string());
                    }
                }
                _ => {}
            }
        };
        drop(lines);
        self.close_query();
        res
    }

    /// `PRINT 'topic'` through `/query`: one text row per record.
    async fn print(&mut self, stmt: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        self.begin();
        let body = json!({ "ksql": format!("{};", stmt.trim().trim_end_matches(';')), "streamsProperties": self.props() });
        let resp = self
            .conn
            .post("/query")
            .header("Content-Type", KSQL_JSON)
            .body(body.to_string())
            .send()
            .await
            .map_err(http_error)?;
        let mut lines = Lines::new(check(resp).await?);
        out.begin_result(vec![ResultColumn {
            name: "record".into(),
            type_name: String::new(),
            vector: None,
        }]);
        let deadline = Some(Instant::now() + self.push_timeout);
        loop {
            match self.next_line(&mut lines, deadline).await {
                Ok(Some(l)) if l.trim().is_empty() => continue,
                Ok(Some(l)) => {
                    out.push_row(vec![l.into()], max_rows);
                    let r = out.results.last_mut().expect("a result set");
                    if r.rows.len() >= max_rows {
                        cut_short(out);
                        return Ok(());
                    }
                }
                Ok(None) => return Ok(()),
                Err(Stop::Timeout) => {
                    out.info(format!(
                        "PRINT se detuvo a los {} s.",
                        self.push_timeout.as_secs()
                    ));
                    cut_short(out);
                    return Ok(());
                }
                Err(Stop::Cancelled) => return Err(Error::Cancelled),
                Err(Stop::Failed(e)) => return Err(e),
            }
        }
    }

    /// The next line, unless the deadline passes or the user cancels first.
    async fn next_line(
        &self,
        lines: &mut Lines,
        deadline: Option<Instant>,
    ) -> std::result::Result<Option<String>, Stop> {
        let notified = self.in_flight.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.in_flight.cancelled.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        let sleep = async {
            match deadline {
                Some(d) => tokio::time::sleep_until(d.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            l = lines.next() => l.map_err(Stop::Failed),
            _ = sleep => Err(Stop::Timeout),
            _ = notified => Err(Stop::Cancelled),
        }
    }

    /// Ask the server to end the transient query (dropping the connection
    /// also ends it; this makes it prompt).
    fn close_query(&self) {
        let Some(id) = self
            .in_flight
            .query_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        let conn = self.conn.clone();
        self.rt.spawn(async move {
            let _ = conn
                .post("/close-query")
                .header("Content-Type", "application/json")
                .body(json!({ "queryId": id }).to_string())
                .send()
                .await;
        });
    }

    async fn names(&mut self, stmt: &str, field: &str) -> Result<Vec<String>> {
        let ents = self.ksql(stmt).await?;
        Ok(ents
            .iter()
            .filter_map(|e| e.get(field).and_then(Value::as_array))
            .flatten()
            .filter_map(|x| x.get("name").and_then(Value::as_str).map(str::to_string))
            .collect())
    }
}

enum Stop {
    Timeout,
    Cancelled,
    Failed(Error),
}

/// Lines of a streamed body.
struct Lines {
    resp: reqwest::Response,
    buf: Vec<u8>,
    eof: bool,
}

impl Lines {
    fn new(resp: reqwest::Response) -> Self {
        Self {
            resp,
            buf: Vec::new(),
            eof: false,
        }
    }

    async fn next(&mut self) -> Result<Option<String>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                return Ok(Some(
                    String::from_utf8_lossy(&line)
                        .trim_end_matches(['\n', '\r'])
                        .to_string(),
                ));
            }
            if self.eof {
                return Ok((!self.buf.is_empty()).then(|| {
                    String::from_utf8_lossy(&std::mem::take(&mut self.buf)).into_owned()
                }));
            }
            match self.resp.chunk().await.map_err(http_error)? {
                Some(c) => self.buf.extend_from_slice(&c),
                None => self.eof = true,
            }
        }
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

fn cell(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => json_i64(i),
            None => n.as_f64().map_or(Value::Number(n), json_f64),
        },
        Value::Array(_) | Value::Object(_) => Value::String(v.to_string()),
        v => v,
    }
}

/// `{"type": "ARRAY", "memberSchema": {"type": "STRING"}}` → `ARRAY<STRING>`.
fn schema_type(s: &Value) -> String {
    let ty = s.get("type").and_then(Value::as_str).unwrap_or_default();
    match ty {
        "ARRAY" => format!(
            "ARRAY<{}>",
            s.get("memberSchema").map(schema_type).unwrap_or_default()
        ),
        "MAP" => format!(
            "MAP<STRING, {}>",
            s.get("memberSchema").map(schema_type).unwrap_or_default()
        ),
        "STRUCT" => {
            let fields = s
                .get("fields")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let inner: Vec<String> = fields
                .iter()
                .map(|f| {
                    format!(
                        "{} {}",
                        text(&f["name"]),
                        f.get("schema").map(schema_type).unwrap_or_default()
                    )
                })
                .collect();
            format!("STRUCT<{}>", inner.join(", "))
        }
        "DECIMAL" => {
            let p = s
                .pointer("/parameters/precision")
                .map(text)
                .unwrap_or_default();
            let sc = s.pointer("/parameters/scale").map(text).unwrap_or_default();
            format!("DECIMAL({p}, {sc})")
        }
        t => t.to_string(),
    }
}

/// A `/ksql` entity as rows: the first list of objects it carries (streams,
/// topics, fields…), or its scalar fields as one row.
fn entity_table(e: &Value, max_rows: usize, out: &mut QueryOutcome) {
    let Some(obj) = e.as_object() else { return };
    let list = obj
        .iter()
        .filter(|(k, _)| k.as_str() != "warnings")
        .find_map(|(_, v)| {
            v.as_array()
                .filter(|a| a.iter().all(Value::is_object) && !a.is_empty())
        })
        .or_else(|| {
            obj.get("sourceDescription")
                .and_then(|d| d.get("fields"))
                .and_then(Value::as_array)
        });
    let rows: Vec<Map<String, Value>> = match list {
        Some(a) => a.iter().filter_map(|x| x.as_object().cloned()).collect(),
        None => {
            let m: Map<String, Value> = obj
                .iter()
                .filter(|(k, v)| {
                    !k.starts_with('@') && k.as_str() != "statementText" && !v.is_array()
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            vec![m]
        }
    };
    let mut cols: Vec<String> = Vec::new();
    for r in &rows {
        for k in r.keys() {
            if !cols.contains(k) {
                cols.push(k.clone());
            }
        }
    }
    // serde_json maps are sorted: at least put the name first.
    if let Some(i) = cols.iter().position(|c| c == "name") {
        let n = cols.remove(i);
        cols.insert(0, n);
    }
    out.begin_result(
        cols.iter()
            .map(|c| ResultColumn {
                name: c.clone(),
                type_name: String::new(),
                vector: None,
            })
            .collect(),
    );
    for r in rows {
        let row = cols
            .iter()
            .map(|c| match r.get(c) {
                // DESCRIBE's field schemas read better as type names.
                Some(s @ Value::Object(o)) if c == "schema" && o.contains_key("type") => {
                    Value::String(schema_type(s))
                }
                Some(v) => cell(v.clone()),
                None => Value::Null,
            })
            .collect();
        out.push_row(row, max_rows);
    }
}

/// A push query (or PRINT) stopped before its end, at the cap or its
/// time: the total is only how far it got ("5.000+"). It is never counted.
fn cut_short(out: &mut QueryOutcome) {
    if let Some(r) = out.results.last_mut() {
        r.truncated = true;
        r.total_exact = false;
    }
}

fn apply_entities(ents: Vec<Value>, stmt: &str, max_rows: usize, out: &mut QueryOutcome) {
    if ents.is_empty() {
        // INSERT … VALUES answers with nothing.
        let one = words(stmt).first().map(String::as_str) == Some("INSERT");
        out.push_affected(u64::from(one));
    }
    for e in ents {
        for w in e
            .get("warnings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.warning(text(w.get("message").unwrap_or(w)));
        }
        match e.get("@type").and_then(Value::as_str) {
            Some("currentStatus") => {
                if let Some(m) = e.pointer("/commandStatus/message").and_then(Value::as_str) {
                    out.info(m.to_string());
                }
                out.push_affected(0);
            }
            _ => entity_table(&e, max_rows, out),
        }
    }
}

#[async_trait]
impl Session for KsqlSession {
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }
    async fn server_version(&mut self) -> Result<String> {
        let rb = self
            .conn
            .auth(self.conn.http.get(format!("{}/info", self.conn.base)));
        let resp = check(rb.send().await.map_err(http_error)?).await?;
        let v: Value = resp.json().await.map_err(Error::query)?;
        Ok(format!(
            "ksqlDB {}",
            v.pointer("/KsqlServerInfo/version")
                .map(text)
                .unwrap_or_default()
        ))
    }

    /// `SHOW PROPERTIES`, `/info` and the user's UDFs (see [`settings`]).
    async fn server_settings(
        &mut self,
        _database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        settings::read(self).await
    }

    /// `SHOW FUNCTIONS` (built-ins and UDFs), detailed from the static
    /// catalog; the static catalog alone when it can't be read (see
    /// [`functions`]).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        match self.ksql(functions::SHOW_FUNCTIONS).await {
            Ok(answer) => {
                if let Some(catalog) = functions::from_show_functions(&answer) {
                    return Ok(catalog);
                }
            }
            Err(e) => tracing::debug!("ksqldb SHOW FUNCTIONS: {e}"),
        }
        Ok(functions::static_catalog())
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    /// No `list_objects_page`: `SHOW STREAMS`, `SHOW TABLES` and
    /// `SHOW TOPICS` take no filter, order or limit, so a page would read
    /// the same whole lists this does; the app reads them once and pages
    /// them itself.
    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let mut out = Vec::new();
        for (stmt, field, kind) in [
            ("SHOW STREAMS", "streams", kinds::STREAM),
            ("SHOW TABLES", "tables", kinds::TABLE),
            ("SHOW TOPICS", "topics", kinds::TOPIC),
        ] {
            let mut names = self.names(stmt, field).await?;
            names.retain(|n| {
                n != PROCESSING_LOG && !n.starts_with('_') && !n.ends_with("ksql_processing_log")
            });
            names.sort();
            out.extend(names.into_iter().map(|name| DbObject {
                kind: kind.into(),
                schema: None,
                name,
                parent: None,
            }));
        }
        Ok(out)
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        if obj.kind == kinds::TOPIC {
            return Ok(Vec::new());
        }
        let d = self.describe(&obj.name).await?;
        Ok(d.get("fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|f| ColumnInfo {
                name: text(&f["name"]),
                data_type: f.get("schema").map(schema_type).unwrap_or_default(),
                nullable: true,
                primary_key: matches!(
                    f.get("type").and_then(Value::as_str),
                    Some("KEY" | "PRIMARY_KEY")
                ),
                auto_increment: false,
                default_value: None,
            })
            .collect())
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        if obj.kind == kinds::TOPIC {
            return Ok(None);
        }
        let d = self.describe(&obj.name).await?;
        Ok(d.get("statement")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty()))
    }

    async fn monitor(&mut self) -> Result<dbine_driver::MonitorSnapshot> {
        self.snapshot().await
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        KsqlSession::processes(self).await
    }

    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        self.terminate(id).await
    }

    /// Persistent queries (see [`jobs`]).
    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        self.server_jobs().await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        self.server_job_detail(id).await
    }

    /// `TERMINATE`: the query is gone for good.
    async fn stop_job(&mut self, id: &str) -> Result<()> {
        self.stop_server_job(id).await
    }

    /// `RESUME` / `PAUSE`.
    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.set_server_job_enabled(id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.server_job_script(id).await
    }

    /// Persistent queries in the designer (see [`scheduler`]).
    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        self.scheduler_info_impl().await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        self.scheduler_items_impl(kind).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        self.scheduler_form_impl(kind, id).await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        self.scheduler_script_impl(kind, id, values).await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        self.scheduler_save_impl(kind, id, values).await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        self.scheduler_delete_script_impl(kind, id).await
    }

    /// `TERMINATE`.
    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        self.scheduler_delete_impl(kind, id).await
    }

    /// The errors each persistent query keeps.
    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        self.scheduler_logs_impl().await
    }

    /// A pull query read to the end, typed by its column types.
    async fn read_batches(
        &mut self,
        spec: &dbine_driver::transfer::ReadSpec,
        sink: dbine_driver::transfer::BatchSinkRef,
    ) -> Result<u64> {
        self.transfer_read(spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::transfer::LoadSpec,
        _columns: &[dbine_driver::transfer::TransferColumn],
        source: &mut dyn dbine_driver::transfer::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        self.transfer_load(spec, source, progress).await
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let ents = self
            .ksql("SHOW STREAMS EXTENDED; SHOW TABLES EXTENDED")
            .await?;
        let mut out = ddl::from_descriptions(
            ents.iter()
                .filter_map(|e| e.get("sourceDescriptions").and_then(Value::as_array))
                .flatten(),
        );
        out.retain(|t| t.name != PROCESSING_LOG && !t.name.starts_with('_'));
        Ok(out)
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        if obj.kind == kinds::TOPIC {
            return format!(
                "PRINT '{}' FROM BEGINNING LIMIT {limit};",
                obj.name.replace('\'', "''")
            );
        }
        format!(
            "SELECT * FROM {} EMIT CHANGES LIMIT {limit};",
            quote_ident(Quote::Backtick, &obj.name)
        )
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let own = out.current_statement.is_none();
        let units = split_script(text, &dialect());
        for (i, u) in units
            .iter()
            .filter(|u| u.kind != StatementKind::ClientCommand)
            .enumerate()
        {
            let step = steps::Step::start(out, own, i, u.start, u.line);
            let r = self.statement(&u.text, max_rows, out).await;
            step.end(out, r)?;
        }
        Ok(())
    }

    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let mut noted = false;
        for stmt in split_statements(text) {
            if explainable(&stmt) {
                let ents = self
                    .ksql(&format!("EXPLAIN {}", stmt.trim().trim_end_matches(';')))
                    .await?;
                match ents.iter().find_map(|e| e.get("queryDescription")) {
                    Some(d) => out.plans.push(plan::from_description(&stmt, d)),
                    None => out.info(format!(
                        "ksqlDB no devolvió un plan para «{}».",
                        short(&stmt)
                    )),
                }
                if analyze && !noted {
                    out.info(
                        "ksqlDB no da cifras reales por operador: se muestra el plan estimado junto al resultado.",
                    );
                    noted = true;
                }
            } else if !analyze && !matches!(route(&stmt), Route::Set(..) | Route::Unset(_)) {
                out.info(format!(
                    "Sin plan para «{}»: ksqlDB solo explica consultas.",
                    short(&stmt)
                ));
            }
            // SET / UNSET shape the plans after them; the rest only runs
            // when asked to.
            if analyze || matches!(route(&stmt), Route::Set(..) | Route::Unset(_)) {
                self.execute(&stmt, max_rows, out).await?;
            }
        }
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let in_flight = self.in_flight.clone();
        Some(Arc::new(move || {
            in_flight.cancelled.store(true, Ordering::SeqCst);
            in_flight.notify.notify_waiters();
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saved connections keep `encrypt` / `trust_server_certificate`'s
    /// scheme and checks; new ones are https, verified; `verifyHost=false`
    /// skips only the host name.
    #[test]
    fn tls_options() {
        let f = info().fields;
        tls_http::assert_legacy_and_defaults(&f);
        let mut cfg = tls_http::new_connection(&f);
        cfg.options.insert("verifyHost".into(), "false".into());
        assert_eq!(tls_http::effect(&cfg, &f), (true, false, true));
        assert_eq!(cfg.tls_level(&f), Some(TlsLevel::VerifyCa));
    }

    #[test]
    fn deletes_are_unsupported() {
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: "t".into(),
        };
        let d = &drivers()[0];
        assert!(matches!(
            d.delete_script(&t, &[vec![("ID".into(), Value::from(1))]]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn what_explain_takes() {
        assert!(explainable("select * from s emit changes"));
        assert!(explainable("CREATE STREAM s2 AS SELECT * FROM s"));
        assert!(explainable("INSERT INTO s2 SELECT * FROM s"));
        assert!(!explainable(
            "CREATE STREAM s (id INT) WITH (kafka_topic='t', value_format='JSON')"
        ));
        assert!(!explainable("SHOW STREAMS"));
    }

    #[test]
    fn statements_are_routed() {
        assert_eq!(
            route("select * from s emit changes limit 3"),
            Route::Query { push: true }
        );
        assert_eq!(
            route("SELECT * FROM t WHERE id = 1"),
            Route::Query { push: false }
        );
        assert_eq!(route("PRINT 'x' FROM BEGINNING"), Route::Print);
        assert_eq!(
            route("SET 'auto.offset.reset' = 'latest'"),
            Route::Set("auto.offset.reset".into(), "latest".into())
        );
        assert_eq!(
            route("UNSET 'auto.offset.reset'"),
            Route::Unset("auto.offset.reset".into())
        );
        assert_eq!(route("SHOW STREAMS"), Route::Ksql);
    }

    #[test]
    fn entities_become_tables() {
        let ents: Vec<Value> = serde_json::from_str(
            r#"[{"@type":"streams","statementText":"SHOW STREAMS;","streams":[
                  {"type":"STREAM","name":"S1","topic":"s1","isWindowed":false}],"warnings":[]},
                {"@type":"currentStatus","commandStatus":{"status":"SUCCESS","message":"Stream created"},"warnings":[{"message":"w"}]}]"#,
        )
        .unwrap();
        let mut out = QueryOutcome::default();
        apply_entities(ents, "SHOW STREAMS", 10, &mut out);
        // "name" first; the rest keep the server's order only when serde_json's
        // preserve_order is on (it is in the app, through bson), so compare as a set.
        let cols: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(cols[0], "name");
        let mut rest = cols[1..].to_vec();
        rest.sort_unstable();
        assert_eq!(rest, ["isWindowed", "topic", "type"]);
        assert_eq!(out.results[0].rows[0][0], json!("S1"));
        assert_eq!(out.results[1].rows_affected, Some(0));
        assert_eq!(out.messages, ["w", "Stream created"]);
    }

    #[test]
    fn schema_types_read_like_ddl() {
        let s = json!({"type":"STRUCT","fields":[{"name":"A","schema":{"type":"ARRAY","memberSchema":{"type":"INTEGER"}}}]});
        assert_eq!(schema_type(&s), "STRUCT<A ARRAY<INTEGER>>");
        assert_eq!(cell(json!([1, "x"])), json!("[1,\"x\"]"));
    }
}
