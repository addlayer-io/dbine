//! InfluxDB 1.x with InfluxQL: `/query?q=…&db=…`, answered in JSON. Also
//! serves the 1.x compatibility API of InfluxDB 2 and 3. Reads go by GET,
//! so on a read-only connection the server itself refuses writes.

use crate::http::{self, send_err};
use crate::monitor;
use crate::plan;
use crate::processes;
use crate::profiler;
use dbine_driver::{
    async_trait, json_f64, json_i64, json_u64, kinds, ColumnDef, ColumnInfo, ConnectionConfig,
    CreateTemplate, DbObject, DriverInfo, Error, Family, Field, KeyDef, Language, MonitorSnapshot,
    ObjectKindInfo, ObjectRef, Plan, QueryOutcome, Result, ResultColumn, Session, TableSchema,
    TlsLevel, TlsSupport,
};
use serde_json::Value as J;
use std::collections::BTreeMap;

pub fn info() -> DriverInfo {
    DriverInfo {
        tls: TlsSupport::Configurable,
        tls_port: None,
        id: "influxdb1",
        name: "InfluxDB 1 (InfluxQL)",
        family: Family::TimeSeries,
        language: Language::Sql,
        dialect: "influxql",
        default_port: 8086,
        fields: vec![
            Field::host(),
            Field::port(),
            Field::database(),
            Field::username(),
            Field::password(),
            // The influx CLI's -ssl and -unsafeSsl.
            Field::tls_switch(
                "ssl",
                "ssl",
                TlsLevel::VerifyFull,
                TlsLevel::Off,
                true,
                ["false", "false", "true", "true"],
            )
            .help("Cifra la conexión con TLS y verifica el certificado. Si el servidor es una URL, manda su esquema."),
            Field::tls_skip_verify("unsafeSsl", "unsafeSsl", false, ["false", "true", "false", "true"])
                .help("No verifica el certificado del servidor."),
            // The influx CLI has no CA option: curl's.
            Field::tls_cacert(),
            Field::read_only(),
        ],
        databases_label: "Bases de datos",
        has_schemas: false,
        object_kinds: vec![ObjectKindInfo::new(
            kinds::MEASUREMENT,
            "Measurements",
            true,
            true,
            false,
        )],
    }
}

/// Retention policies and continuous queries: the objects InfluxQL creates
/// besides databases. `mi_base` is the database to change.
pub fn templates() -> Vec<CreateTemplate> {
    vec![
        CreateTemplate {
            kind: "retention_policy",
            label: "Nueva política de retención",
            template: "CREATE RETENTION POLICY \"{name}\" ON \"mi_base\" DURATION 30d REPLICATION 1 SHARD DURATION 1d".into(),
        },
        CreateTemplate {
            kind: "continuous_query",
            label: "Nueva consulta continua",
            template: "CREATE CONTINUOUS QUERY \"{name}\" ON \"mi_base\"\nBEGIN\n  SELECT mean(\"value\") INTO \"cpu_1h\"\n  \
                       FROM \"cpu\"\n  GROUP BY time(1h), *\nEND"
                .into(),
        },
    ]
}

/// Measurements with their tags and fields from `SHOW MEASUREMENTS`,
/// `SHOW TAG KEYS` and `SHOW FIELD KEYS` answers (one result each). Like
/// [`Session::columns`]: `time` and the tags key the series.
pub fn schema_tables(results: &[J]) -> Vec<TableSchema> {
    let series = |i: usize| -> Vec<J> {
        results
            .get(i)
            .and_then(|r| r.get("series"))
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let rows = |s: &J| -> Vec<Vec<J>> {
        s.get("values")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_array().cloned())
            .collect()
    };
    let mut tables: BTreeMap<String, TableSchema> = BTreeMap::new();
    for s in series(0) {
        for r in rows(&s) {
            let name = str_at(&r, 0);
            let time = ColumnDef {
                name: "time".into(),
                data_type: "time".into(),
                nullable: false,
                ..Default::default()
            };
            let t = TableSchema {
                kind: kinds::MEASUREMENT.into(),
                name: name.clone(),
                columns: vec![time],
                primary_key: Some(KeyDef {
                    name: None,
                    columns: vec!["time".into()],
                }),
                ..Default::default()
            };
            tables.insert(name, t);
        }
    }
    for (i, tag) in [(1, true), (2, false)] {
        for s in series(i) {
            let Some(t) = s
                .get("name")
                .and_then(|n| n.as_str())
                .and_then(|n| tables.get_mut(n))
            else {
                continue;
            };
            for r in rows(&s) {
                let name = str_at(&r, 0);
                if tag {
                    if let Some(pk) = &mut t.primary_key {
                        pk.columns.push(name.clone());
                    }
                    let options = [("tag".to_string(), "true".to_string())].into();
                    t.columns.push(ColumnDef {
                        name,
                        data_type: "tag".into(),
                        nullable: false,
                        options,
                        ..Default::default()
                    });
                } else {
                    t.columns.push(ColumnDef {
                        name,
                        data_type: str_at(&r, 1),
                        ..Default::default()
                    });
                }
            }
        }
    }
    tables.into_values().collect()
}

pub struct InfluxQlSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    http: reqwest::Client,
    base: String,
    username: String,
    password: String,
    db: Option<String>,
    /// Retention policy set with `USE db.rp`.
    rp: Option<String>,
    pub(crate) read_only: bool,
    /// The running profiler, if any.
    profiler: Option<profiler::V1State>,
}

pub async fn connect(cfg: &ConnectionConfig, database: Option<&str>) -> Result<Box<dyn Session>> {
    let db = database
        .filter(|d| !d.is_empty())
        .or(Some(cfg.database.as_str()).filter(|d| !d.is_empty()));
    let (http, base, pin) = http::client(cfg, &info().fields, 8086)?;
    let mut s = InfluxQlSession {
        tls_pin: None,
        http,
        base,
        username: cfg.username_or_empty().to_string(),
        password: cfg.password_or_empty().to_string(),
        db: db.map(str::to_string),
        rp: None,
        read_only: cfg.read_only,
        profiler: None,
    };
    // Checks the credentials (with auth disabled anything passes).
    s.query("SHOW DATABASES")
        .await
        .map_err(|e| match e {
            Error::Query(m) if m.contains("authorization") || m.contains("authentication") => {
                Error::AuthFailed(m)
            }
            e => e,
        })
        .map_err(|e| pin.explain(e))?;
    s.tls_pin = pin.seen();
    Ok(Box::new(s))
}

/// An InfluxQL identifier, always double-quoted.
pub fn ident(name: &str) -> String {
    format!("\"{}\"", http::escape(name, '"'))
}

/// `DELETE FROM "m" WHERE time = … AND "tag" = '…'` per point. InfluxQL
/// deletes by time and tags only (its key: `time` plus every tag), and a
/// missing tag compares as `''`. Without a time in the key the statement
/// would drop the series' whole history, so it's refused.
pub fn delete_script(measurement: &str, keys: &[Vec<(String, J)>]) -> Result<String> {
    let mut out = Vec::new();
    for key in keys {
        let Some(time) = key
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("time"))
            .map(|(_, v)| v)
            .filter(|v| !v.is_null())
        else {
            return Err(Error::Unsupported(
                "InfluxQL borra un punto por su marca de tiempo y sus tags: la clave de la fila tiene que incluir la columna time".into(),
            ));
        };
        let mut conds = vec![match time {
            J::Number(n) => format!("time = {n}"),
            J::String(s) => format!("time = '{}'", http::escape(s, '\'')),
            other => format!("time = '{}'", http::escape(&other.to_string(), '\'')),
        }];
        conds.extend(
            key.iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("time"))
                .map(|(k, v)| match v {
                    J::Null => format!("{} = ''", ident(k)),
                    J::String(s) => format!("{} = '{}'", ident(k), http::escape(s, '\'')),
                    other => format!(
                        "{} = '{}'",
                        ident(k),
                        http::escape(&other.to_string(), '\'')
                    ),
                }),
        );
        out.push(format!(
            "DELETE FROM {} WHERE {};",
            ident(measurement),
            conds.join(" AND ")
        ));
    }
    Ok(out.join("\n"))
}

/// `USE db` / `USE db.rp` / `USE "d b"."r p"` (the influx CLI's).
fn use_target(stmt: &str) -> Option<(String, Option<String>)> {
    let s = stmt.trim();
    let rest = s
        .get(..4)
        .filter(|h| h.eq_ignore_ascii_case("use "))
        .map(|_| s[4..].trim())?;
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                while let Some(n) = chars.next() {
                    match n {
                        '\\' => cur.extend(chars.next()),
                        '"' => break,
                        n => cur.push(n),
                    }
                }
            }
            '.' => parts.push(std::mem::take(&mut cur)),
            c if c.is_whitespace() => return None,
            c => cur.push(c),
        }
    }
    parts.push(cur);
    match parts.as_slice() {
        [db] if !db.is_empty() => Some((db.clone(), None)),
        [db, rp] if !db.is_empty() && !rp.is_empty() => Some((db.clone(), Some(rp.clone()))),
        _ => None,
    }
}

/// A unit whose first line is a `USE` (the influx CLI reads a script line
/// by line, so `USE db` needs no `;`): that line, and the rest of the unit
/// as a unit of its own, from its first token (comment and blank lines
/// before it left out, as the splitter leaves them out of any unit, so a
/// `USE` after a comment is read as one too). `(None, None)` for any other
/// unit.
fn use_line(
    u: &dbine_driver::ScriptStatement,
) -> (Option<String>, Option<dbine_driver::ScriptStatement>) {
    let first = u.text.split(char::is_whitespace).next().unwrap_or_default();
    if !first.eq_ignore_ascii_case("use") {
        return (None, None);
    }
    let Some(nl) = u.text.find('\n') else {
        return (Some(u.text.clone()), None);
    };
    let head = u.text[..nl].trim().to_string();
    // Only comments and blanks after the line: nothing more to run.
    let Some(next) =
        dbine_driver::sql::split_script(&u.text[nl + 1..], &dbine_driver::ScriptDialect::generic())
            .into_iter()
            .next()
    else {
        return (Some(head), None);
    };
    let skip = nl + 1 + next.start;
    let next = dbine_driver::ScriptStatement {
        text: u.text[skip..].to_string(),
        start: u.start + skip,
        line: u.line + u.text[..skip].matches('\n').count() as u32,
        ..u.clone()
    };
    (Some(head), Some(next))
}

/// The script's units as the influx CLI reads it: statements end at `;`,
/// and a `USE db[.rp]` line ends at its line (no `;` needed), a unit of
/// its own with its own number. The app runs these one by one (the
/// driver's `split_script`), and `execute` cuts what it gets the same way.
pub(crate) fn units(text: &str) -> Vec<dbine_driver::ScriptStatement> {
    let mut units = Vec::new();
    let mut queue: std::collections::VecDeque<_> =
        dbine_driver::sql::split_script(text, &dbine_driver::ScriptDialect::generic()).into();
    while let Some(u) = queue.pop_front() {
        match use_line(&u) {
            (Some(head), rest) if use_target(&head).is_some() => {
                if let Some(rest) = rest {
                    queue.push_front(rest);
                }
                units.push(dbine_driver::ScriptStatement {
                    end: u.start + head.len(),
                    text: head,
                    ..u
                });
            }
            _ => units.push(u),
        }
    }
    units
}

/// A refused request: `error parsing query: … at line L, char C` placed in
/// `text` (the request started at `base`).
fn parse_error(msg: &str, text: &str, base: usize) -> Error {
    let num = |key: &str| -> Option<usize> {
        let at = msg.rfind(key)?;
        msg[at + key.len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()
    };
    let (Some(line), Some(ch)) = (num("at line "), num(", char ")) else {
        return Error::Query(msg.to_string());
    };
    let q = &text[base..];
    let mut start = 0;
    for _ in 1..line.max(1) {
        match q[start..].find('\n') {
            Some(i) => start += i + 1,
            None => return Error::Query(msg.to_string()),
        }
    }
    let end = q[start..].find('\n').map_or(q.len(), |e| start + e);
    let off = base
        + start
        + q[start..end]
            .char_indices()
            .nth(ch.saturating_sub(1))
            .map_or(end - start, |(i, _)| i);
    let line = text[..off].matches('\n').count() as u32 + 1;
    dbine_driver::ScriptError::new(msg)
        .at_offset(off)
        .at_line(line)
        .into()
}

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each unit read-only mode refuses
/// ([`first_write`]); `USE` lines only switch the database. The splitter
/// never fails, so it always answers.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    Some(
        units(text)
            .into_iter()
            .filter(|u| use_target(&u.text).is_none())
            .filter_map(|u| {
                first_write(&u.text).map(|w| dbine_driver::Change {
                    keyword: w,
                    start: u.start,
                    end: u.end,
                    line: u.line,
                })
            })
            .collect(),
    )
}

/// Statement kinds that only read; `SELECT … INTO` writes and is refused too.
pub fn first_write(script: &str) -> Option<String> {
    for stmt in dbine_driver::sql::split_statements(script) {
        let words: Vec<String> = stmt
            .split(|c: char| c.is_whitespace() || c == '(' || c == ',')
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        let first = words.first().cloned().unwrap_or_default();
        if !matches!(first.as_str(), "select" | "show" | "explain" | "use") {
            return Some(first.to_uppercase());
        }
        // `INTO` can touch the previous token (`*INTO`, `mean(x)INTO`), so look
        // for it among every run of word characters, not whitespace words.
        if first == "select"
            && stmt
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|w| w.eq_ignore_ascii_case("into"))
        {
            return Some("SELECT … INTO".into());
        }
    }
    None
}

impl InfluxQlSession {
    /// Why `USE db[.rp]` can't switch, as the influx CLI checks it: the
    /// database (or the retention policy) isn't on the server. `None` when
    /// it is, or when the server won't list them (then the next statement
    /// tells).
    async fn missing(&mut self, db: &str, rp: Option<&str>) -> Option<String> {
        let names = |rows: Vec<Vec<J>>| rows.iter().map(|r| str_at(r, 0)).collect::<Vec<_>>();
        let dbs = names(self.first_column("SHOW DATABASES").await.ok()?);
        if !dbs.iter().any(|d| d == db) {
            return Some(format!(
                "La base de datos «{db}» no existe. Ejecutá SHOW DATABASES para ver las que hay."
            ));
        }
        let rp = rp?;
        let rps = names(
            self.first_column(&format!("SHOW RETENTION POLICIES ON {}", ident(db)))
                .await
                .ok()?,
        );
        (!rps.iter().any(|r| r == rp))
            .then(|| format!("La política de retención «{rp}» no existe en «{db}»."))
    }

    /// Consecutive statements of `text` in one request; a failure placed
    /// in `text` (the parser's `at line L, char C`, or the statement the
    /// server stopped at).
    async fn run_chunk(
        &self,
        text: &str,
        units: &[&dbine_driver::ScriptStatement],
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let (Some(first), Some(last)) = (units.first(), units.last()) else {
            return Ok(());
        };
        let q = &text[first.start..last.end];
        let v = match self.raw(q, first_write(q).is_some()).await {
            Ok(v) => v,
            Err(Error::Query(m)) => return Err(parse_error(&m, text, first.start)),
            Err(e) => return Err(e),
        };
        for (i, r) in v
            .get("results")
            .and_then(|r| r.as_array())
            .into_iter()
            .flatten()
            .enumerate()
        {
            for m in r
                .get("messages")
                .and_then(|m| m.as_array())
                .into_iter()
                .flatten()
            {
                if let Some(t) = m.get("text").and_then(|t| t.as_str()) {
                    match m.get("level").and_then(|l| l.as_str()) {
                        Some("warning") => out.warning(t),
                        _ => out.info(t),
                    }
                }
            }
            if let Some(e) = r.get("error").and_then(|e| e.as_str()) {
                let n = r
                    .get("statement_id")
                    .and_then(|n| n.as_u64())
                    .map_or(i, |n| n as usize);
                let u = units.get(n).unwrap_or(first);
                let line = text[..u.start].matches('\n').count() as u32 + 1;
                return Err(dbine_driver::ScriptError::new(e)
                    .at_offset(u.start)
                    .at_line(line)
                    .into());
            }
            let tables = statement_tables(r);
            if tables.is_empty() {
                out.push_affected(0);
            }
            for (header, rows) in tables {
                out.begin_result(
                    header
                        .into_iter()
                        .map(|name| ResultColumn {
                            name,
                            type_name: String::new(),
                            vector: None,
                        })
                        .collect(),
                );
                for row in rows {
                    out.push_row(row, max_rows);
                }
            }
        }
        Ok(())
    }

    /// One request with the whole script; InfluxDB runs its statements in
    /// order and answers one result per statement.
    async fn raw(&self, q: &str, write: bool) -> Result<J> {
        let mut params = vec![("q", q)];
        if let Some(db) = &self.db {
            params.push(("db", db.as_str()));
        }
        if let Some(rp) = &self.rp {
            params.push(("rp", rp.as_str()));
        }
        let req = if write {
            self.http.post(format!("{}/query", self.base)).form(&params)
        } else {
            self.http.get(format!("{}/query", self.base)).query(&params)
        };
        let req = if self.username.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        };
        let resp = req.send().await.map_err(send_err)?;
        let v: J = serde_json::from_str(&http::text(resp).await?)?;
        if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
            return Err(Error::Query(e.to_string()));
        }
        Ok(v)
    }

    /// A read with its results, stopping at the first failing statement.
    pub(crate) async fn query(&mut self, q: &str) -> Result<Vec<J>> {
        let v = self.raw(q, false).await?;
        let results = v
            .get("results")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();
        if let Some(e) = results
            .iter()
            .find_map(|r| r.get("error").and_then(|e| e.as_str()))
        {
            return Err(Error::Query(e.to_string()));
        }
        Ok(results)
    }

    /// A statement that writes (by POST) in `db`, whatever database the
    /// session uses, failing on its error.
    pub(crate) async fn write_on(&self, db: &str, q: &str) -> Result<()> {
        let req = self
            .http
            .post(format!("{}/query", self.base))
            .form(&[("q", q), ("db", db)]);
        let req = if self.username.is_empty() {
            req
        } else {
            req.basic_auth(&self.username, Some(&self.password))
        };
        let resp = req.send().await.map_err(send_err)?;
        let v: J = serde_json::from_str(&http::text(resp).await?)?;
        let error = v.get("error").and_then(|e| e.as_str()).or_else(|| {
            v.get("results")
                .and_then(|r| r.as_array())
                .into_iter()
                .flatten()
                .find_map(|r| r.get("error").and_then(|e| e.as_str()))
        });
        match error {
            Some(e) => Err(Error::Query(e.to_string())),
            None => Ok(()),
        }
    }

    /// A statement that writes (by POST), failing on its error.
    pub(crate) async fn write_statement(&self, q: &str) -> Result<()> {
        let v = self.raw(q, true).await?;
        let results = v
            .get("results")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();
        match results
            .iter()
            .find_map(|r| r.get("error").and_then(|e| e.as_str()))
        {
            Some(e) => Err(Error::Query(e.to_string())),
            None => Ok(()),
        }
    }

    /// The first column of every row, as text lines (EXPLAIN's answer).
    async fn lines(&mut self, q: &str) -> Result<Vec<String>> {
        Ok(self
            .first_column(q)
            .await?
            .iter()
            .map(|r| {
                r.first()
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect())
    }

    /// The first column of every series' rows.
    async fn first_column(&mut self, q: &str) -> Result<Vec<Vec<J>>> {
        let mut out = Vec::new();
        for r in self.query(q).await? {
            for s in r
                .get("series")
                .and_then(|s| s.as_array())
                .into_iter()
                .flatten()
            {
                out.extend(
                    s.get("values")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_array().cloned()),
                );
            }
        }
        Ok(out)
    }
}

fn str_at(row: &[J], i: usize) -> String {
    row.get(i)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

pub fn cell(v: &J) -> J {
    match v {
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                json_i64(i)
            } else if let Some(u) = n.as_u64() {
                json_u64(u)
            } else {
                json_f64(n.as_f64().unwrap_or_default())
            }
        }
        J::String(s) => http::iso_time(s).map_or_else(|| v.clone(), J::String),
        J::Array(_) | J::Object(_) => J::String(v.to_string()),
        other => other.clone(),
    }
}

/// One statement's result as tables: series with the same columns share a
/// table, with the measurement name and tags in front when there are
/// several series or `GROUP BY` tags.
pub fn statement_tables(result: &J) -> Vec<(Vec<String>, Vec<Vec<J>>)> {
    let series = result
        .get("series")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    let tag_keys: Vec<String> = {
        let mut keys: Vec<String> = Vec::new();
        for s in &series {
            for k in s
                .get("tags")
                .and_then(|t| t.as_object())
                .into_iter()
                .flat_map(|t| t.keys())
            {
                if !keys.contains(k) {
                    keys.push(k.clone());
                }
            }
        }
        keys
    };
    let with_name = series.len() > 1;
    let mut tables: Vec<(Vec<String>, Vec<Vec<J>>)> = Vec::new();
    for s in &series {
        let cols: Vec<String> = s
            .get("columns")
            .and_then(|c| c.as_array())
            .into_iter()
            .flatten()
            .filter_map(|c| c.as_str().map(str::to_string))
            .collect();
        let mut header: Vec<String> = Vec::new();
        if with_name {
            header.push("name".into());
        }
        header.extend(tag_keys.iter().cloned());
        header.extend(cols.iter().cloned());
        let name = s.get("name").cloned().unwrap_or(J::Null);
        let tags = s.get("tags").and_then(|t| t.as_object());
        let prefix: Vec<J> = with_name
            .then(|| name.clone())
            .into_iter()
            .chain(
                tag_keys
                    .iter()
                    .map(|k| tags.and_then(|t| t.get(k)).cloned().unwrap_or(J::Null)),
            )
            .collect();
        let rows: Vec<Vec<J>> = s
            .get("values")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .map(|r| {
                prefix
                    .iter()
                    .cloned()
                    .chain(r.as_array().into_iter().flatten().map(cell))
                    .collect()
            })
            .collect();
        match tables.iter_mut().find(|(h, _)| *h == header) {
            Some((_, existing)) => existing.extend(rows),
            None => tables.push((header, rows)),
        }
    }
    tables
}

#[async_trait]
impl Session for InfluxQlSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(changes(text))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }
    /// `SELECT *` chunked, in nanoseconds (see `transfer.rs`).
    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        let cols = crate::transfer::read_columns(&self.columns(&spec.table).await?, &spec.columns)?;
        let mut q = format!("SELECT * FROM {}", ident(&spec.table.name));
        if let Some(f) = spec
            .filter
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
        {
            q.push_str(&format!(" WHERE {f}"));
        }
        let request = |params: &[(&str, &str)]| {
            let mut params = params.to_vec();
            if let Some(db) = &self.db {
                params.push(("db", db.as_str()));
            }
            let req = self.http.get(format!("{}/query", self.base)).query(&params);
            if self.username.is_empty() {
                req
            } else {
                req.basic_auth(&self.username, Some(&self.password))
            }
        };
        // Chunks of any size in bytes: the read cuts their points out as they arrive.
        let chunk = crate::transfer::CHUNK_SIZE.to_string();
        let req = request(&[
            ("q", q.as_str()),
            ("chunked", "true"),
            ("chunk_size", chunk.as_str()),
            ("epoch", "ns"),
        ]);
        crate::transfer::read_influxql(req, &cols, &sink).await
    }

    /// Line protocol to `/write` (see `transfer.rs`).
    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden escribir puntos.".into(),
            ));
        }
        let db = self
            .db
            .clone()
            .ok_or_else(|| Error::Query("No hay una base de datos seleccionada.".into()))?;
        let target = self.columns(&spec.table).await?;
        let url = reqwest::Url::parse_with_params(
            &format!("{}/write", self.base),
            &[("db", db.as_str()), ("precision", "ns")],
        )
        .map_err(|e| Error::Query(e.to_string()))?;
        let auth = if self.username.is_empty() {
            crate::transfer::Auth::None
        } else {
            crate::transfer::Auth::Basic(self.username.clone(), self.password.clone())
        };
        let ep = crate::transfer::Endpoint {
            http: self.http.clone(),
            url: url.into(),
            auth,
            api: crate::Api::InfluxQl,
        };
        crate::transfer::load(
            ep,
            &spec.table.name,
            &target,
            spec,
            columns,
            source,
            progress,
        )
        .await
    }

    async fn server_version(&mut self) -> Result<String> {
        let resp = self
            .http
            .get(format!("{}/ping", self.base))
            .send()
            .await
            .map_err(send_err)?;
        let v = resp
            .headers()
            .get("X-Influxdb-Version")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        Ok(format!("InfluxDB {v}").trim().to_string())
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        let rows = self.first_column("SHOW DATABASES").await?;
        let mut v: Vec<String> = rows
            .iter()
            .map(|r| str_at(r, 0))
            .filter(|d| !d.is_empty() && d != "_internal")
            .collect();
        v.sort();
        Ok(v)
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        if self.db.is_none() {
            return Ok(Vec::new());
        }
        let rows = self.first_column("SHOW MEASUREMENTS").await?;
        Ok(rows
            .iter()
            .map(|r| DbObject {
                kind: kinds::MEASUREMENT.into(),
                schema: None,
                name: str_at(r, 0),
                parent: None,
            })
            .collect())
    }

    /// Two sources (see [`crate::pages`]): the names in ASCII without
    /// capitals, paged by the server; the rest, read whole.
    async fn list_objects_page(
        &mut self,
        q: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        use crate::object_pages::{self, WHOLE_MAX};
        use crate::pages;
        if self.db.is_none() || !pages::wanted(q) {
            return Ok(Default::default());
        }
        let size = q.page_size();
        let off = object_pages::offsets(q, 2);
        let names = |rows: Vec<Vec<J>>| rows.iter().map(|r| str_at(r, 0)).collect::<Vec<_>>();
        let plain = match pages::v1_plain(q, off[0], size) {
            Some(stmt) => names(self.first_column(&stmt).await?),
            None => Vec::new(),
        };
        let rest = names(self.first_column(&pages::v1_rest(q)).await?);
        if rest.len() > WHOLE_MAX {
            return Err(object_pages::unsupported());
        }
        let rest = rest
            .into_iter()
            .filter(|n| !pages::plain_v1(n))
            .map(pages::measurement)
            .collect();
        Ok(object_pages::merge(
            size,
            &off,
            vec![
                plain.into_iter().map(pages::measurement).collect(),
                object_pages::slice(rest, q, off[1], size),
            ],
        ))
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let m = ident(&obj.name);
        let tags = self
            .first_column(&format!("SHOW TAG KEYS FROM {m}"))
            .await?;
        let fields = self
            .first_column(&format!("SHOW FIELD KEYS FROM {m}"))
            .await?;
        let col = |name: String, data_type: String, key: bool| ColumnInfo {
            name,
            data_type,
            nullable: !key,
            primary_key: key,
            auto_increment: false,
            default_value: None,
        };
        let mut out = vec![col("time".into(), "time".into(), true)];
        out.extend(tags.iter().map(|r| col(str_at(r, 0), "tag".into(), true)));
        out.extend(
            fields
                .iter()
                .map(|r| col(str_at(r, 0), str_at(r, 1), false)),
        );
        Ok(out)
    }

    async fn definition(&mut self, _obj: &ObjectRef) -> Result<Option<String>> {
        Ok(None)
    }

    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        if self.db.is_none() {
            return Ok(Vec::new());
        }
        Ok(schema_tables(
            &self
                .query("SHOW MEASUREMENTS; SHOW TAG KEYS; SHOW FIELD KEYS")
                .await?,
        ))
    }

    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.create_database_with(name, &std::collections::BTreeMap::new())
            .await
    }

    /// `CREATE DATABASE … WITH …` (see [`crate::create_db`]).
    async fn create_database_with(
        &mut self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden crear bases.".into(),
            ));
        }
        self.write_statement(&crate::create_db::influxql(name, options)?)
            .await
    }

    async fn drop_database(&mut self, name: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden borrar bases.".into(),
            ));
        }
        if self.db.as_deref() == Some(name) {
            return Err(Error::Query(format!(
                "No se puede borrar «{name}»: es la base de datos de esta conexión."
            )));
        }
        self.write_statement(&format!("DROP DATABASE {}", ident(name)))
            .await
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        format!(
            "SELECT * FROM {} ORDER BY time DESC LIMIT {limit}",
            ident(&obj.name)
        )
    }

    /// Each statement goes to `/query` on its own, as the influx CLI sends
    /// them (with several in one request, 1.x reports a failure before the
    /// last one as "not executed", losing its reason); the first failure
    /// stops the run. `USE db[.rp]` is the CLI's: checked against the
    /// server, it sets the database (and retention policy) of the
    /// statements after it and of later runs, and the tab follows. Like in
    /// the CLI it may end at its line, without `;`.
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        // Units, a `USE` line on its own (the editor's units, see `units`).
        let units: Vec<_> = units(text)
            .into_iter()
            .map(|u| (use_target(&u.text), u))
            .collect();
        if self.read_only {
            if let Some(kw) = units
                .iter()
                .filter(|(t, _)| t.is_none())
                .find_map(|(_, u)| first_write(&u.text))
            {
                return Err(Error::Query(format!(
                    "Conexión de solo lectura: se bloqueó una sentencia {kw}. Solo se permiten lecturas (SELECT, SHOW, EXPLAIN)."
                )));
            }
        }
        for (target, u) in units {
            let Some((db, rp)) = target else {
                self.run_chunk(text, &[&u], max_rows, out).await?;
                continue;
            };
            if let Some(msg) = self.missing(&db, rp.as_deref()).await {
                return Err(dbine_driver::ScriptError::new(msg)
                    .at_offset(u.start)
                    .at_line(u.line)
                    .into());
            }
            out.info(match &rp {
                Some(rp) => format!("Base de datos: {db} (política de retención {rp})"),
                None => format!("Base de datos: {db}"),
            });
            self.db = Some(db.clone());
            self.rp = rp;
            out.push_affected(0);
            if let Some(r) = out.results.last_mut() {
                r.tag = Some("USE".into());
            }
            out.database = Some(db);
        }
        Ok(())
    }

    /// `SHOW STATS`, `SHOW DIAGNOSTICS` and `SHOW QUERIES`, one request each
    /// so a refused one (they need an admin when auth is on) leaves the rest.
    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        crate::security::principals(self).await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        crate::security::grants(self, principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        Ok(crate::security::privileges())
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        let r = tokio::time::timeout(processes::QUERY_LIMIT, self.query("SHOW QUERIES"))
            .await
            .map_err(|_| Error::Query("SHOW QUERIES no respondió a tiempo".into()))??;
        Ok(r.first().map(processes::v1_rows).unwrap_or_default())
    }

    /// `KILL QUERY`. The list's own `SHOW QUERIES` is over by the time
    /// anyone could pick it, so there's no own query to refuse.
    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        let qid = processes::v1_qid(id).ok_or_else(|| {
            Error::Query(format!(
                "«{}» no es un id de consulta de InfluxDB (qid)",
                id.trim()
            ))
        })?;
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden cancelar consultas de otros clientes."
                    .into(),
            ));
        }
        self.write_statement(&format!("KILL QUERY {qid}"))
            .await
            .map_err(|e| match e {
                Error::Query(m) => {
                    Error::Query(format!("no se pudo cancelar la consulta {qid}: {m}"))
                }
                e => e,
            })
    }

    /// Continuous queries (see [`crate::jobs`]).
    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        self.jobs_list().await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        self.job_info(id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        self.job_history(id, limit).await
    }

    async fn run_job(&mut self, _id: &str) -> Result<()> {
        Err(crate::jobs::v1_fixed())
    }

    async fn stop_job(&mut self, _id: &str) -> Result<()> {
        Err(crate::jobs::v1_fixed())
    }

    async fn set_job_enabled(&mut self, _id: &str, _enabled: bool) -> Result<()> {
        Err(crate::jobs::v1_fixed())
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.job_create_script(id).await
    }

    /// Continuous queries managed whole (see [`crate::scheduler::cq`]).
    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        crate::scheduler::cq::info(self).await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        crate::scheduler::check_kind(kind)?;
        crate::scheduler::cq::items(self).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        crate::scheduler::check_kind(kind)?;
        crate::scheduler::cq::form(self, id).await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        crate::scheduler::check_kind(kind)?;
        crate::scheduler::cq::script(self, id, values).await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        crate::scheduler::check_kind(kind)?;
        crate::scheduler::cq::save(self, id, values).await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        crate::scheduler::check_kind(kind)?;
        crate::scheduler::cq::delete_script(self, id).await
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        crate::scheduler::check_kind(kind)?;
        crate::scheduler::cq::delete(self, id).await
    }

    async fn run_job_from(&mut self, _id: &str, _step: &str) -> Result<()> {
        Err(crate::scheduler::cq::no_steps())
    }

    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        crate::scheduler::cq::clear_history(self, id).await
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        let mut answers = Vec::new();
        for q in ["SHOW STATS", "SHOW DIAGNOSTICS", "SHOW QUERIES"] {
            answers.push(match self.query(q).await {
                Ok(r) => r.into_iter().next(),
                Err(e) if e.is_connect() => return Err(e),
                Err(_) => None,
            });
        }
        Ok(monitor::v1_snapshot(
            answers[0].as_ref(),
            answers[1].as_ref(),
            answers[2].as_ref(),
        ))
    }

    async fn profiler_start(
        &mut self,
        opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        let (state, started) = profiler::v1_start(self, opts).await?;
        self.profiler = Some(state);
        Ok(started)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        let mut state = self
            .profiler
            .take()
            .ok_or_else(|| Error::State("el profiler no está iniciado".into()))?;
        let r = profiler::v1_poll(self, &mut state).await;
        self.profiler = Some(state);
        r
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        self.profiler = None;
        Ok(())
    }

    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if analyze && self.read_only {
            if let Some(kw) = first_write(text) {
                return Err(Error::Query(format!(
                    "Conexión de solo lectura: se bloqueó una sentencia {kw}. Solo se permiten lecturas (SELECT, SHOW, EXPLAIN)."
                )));
            }
        }
        for stmt in dbine_driver::sql::split_statements(text) {
            let words: Vec<String> = stmt
                .split(|c: char| c.is_whitespace() || c == '(' || c == ',')
                .filter(|w| !w.is_empty())
                .map(str::to_ascii_lowercase)
                .collect();
            let select = words.first().is_some_and(|w| w == "select");
            // SELECT … INTO writes: EXPLAIN ANALYZE would run it again.
            let writes = select && words.iter().any(|w| w == "into");
            if analyze {
                self.execute(&stmt, max_rows, out).await?;
            }
            if !select {
                if !analyze {
                    out.messages.push(format!(
                        "Sin plan para «{}»: InfluxQL solo explica SELECT.",
                        stmt.trim()
                    ));
                }
                continue;
            }
            let actual = analyze && !writes;
            let lines = self
                .lines(&format!(
                    "EXPLAIN {}{stmt}",
                    if actual { "ANALYZE " } else { "" }
                ))
                .await?;
            let root = if actual {
                plan::influxql_analyze_tree(&lines).unwrap_or_default()
            } else {
                plan::influxql_explain_tree(&lines)
            };
            let raw = lines.join("\n").trim_end().to_string();
            out.plans.push(Plan {
                statement: stmt.clone(),
                root,
                actual,
                raw_format: "text".into(),
                raw,
            });
        }
        Ok(())
    }

    /// `SHOW DIAGNOSTICS`, the build from `/ping` and the retention
    /// policies (see [`crate::settings`]).
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        let ping = self
            .http
            .get(format!("{}/ping", self.base))
            .send()
            .await
            .map_err(send_err)?;
        let header = |k: &str| {
            ping.headers()
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let (version, build) = (header("X-Influxdb-Version"), header("X-Influxdb-Build"));
        let diagnostics = self.query("SHOW DIAGNOSTICS").await;
        let database = database.map(str::to_string).or_else(|| self.db.clone());
        let props = match database.filter(|d| !d.is_empty()) {
            Some(db) => Some(self.properties(&db).await),
            None => None,
        };
        Ok(crate::settings::v1(version, build, diagnostics, props))
    }

    /// Admin or not, from `SHOW USERS` (see `permissions`).
    /// "Propiedades" (see [`crate::properties`]).
    async fn database_properties(
        &mut self,
        database: &str,
    ) -> Result<dbine_driver::DatabaseProperties> {
        self.properties(database).await
    }

    async fn alter_database(
        &mut self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.alter_database_impl(database, changes).await
    }

    async fn permissions(&mut self, database: Option<&str>) -> Result<dbine_driver::Permissions> {
        crate::permissions::v1(self, database).await
    }

    /// InfluxQL's functions for the server's version: it lists none, so they
    /// come from the static catalog (see [`crate::functions`]).
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        let version = self.server_version().await.ok();
        Ok(crate::functions::influxql(version.as_deref()))
    }
}

/// A text as a regular expression that matches it literally, between
/// InfluxQL's `/…/`. A backslash goes as `\x5c` (the regexp's own escape):
/// InfluxQL's scanner passes `\\` through one character at a time, so a
/// value ending in `\` would escape the closing `/`.
pub(crate) fn regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '\\' {
            out.push_str("\\x5c");
            continue;
        }
        if ".+*?()|[]{}^$/".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The same between Flux's `/…/`, which reads `\\` as one escaped
/// backslash.
pub(crate) fn flux_regex_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$/".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The browse query (`SELECT * FROM "m" ORDER BY time DESC LIMIT n`)
/// restricted by the grid's column filters, in InfluxQL: regular
/// expressions for text matches, ORs for lists. InfluxQL can't test for
/// null (a point without the field simply doesn't match).
pub fn filtered_browse(browse: &str, filters: &[dbine_driver::ColumnFilter]) -> Result<String> {
    use dbine_driver::filter::{insert_where, FilterOp};
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let lit = |v: &J| match v {
        J::String(s) => format!("'{}'", http::escape(s, '\'')),
        J::Null => "''".into(),
        J::Number(_) | J::Bool(_) => v.to_string(),
        other => format!("'{}'", http::escape(&other.to_string(), '\'')),
    };
    let mut parts = Vec::new();
    for f in filters {
        let c = if f.column.eq_ignore_ascii_case("time") {
            "time".to_string()
        } else {
            ident(&f.column)
        };
        let first = || {
            f.values.first().ok_or_else(|| {
                Error::Query(format!("el filtro de «{}» necesita un valor", f.column))
            })
        };
        let re = || {
            first().map(|v| {
                regex_literal(
                    &v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
        };
        let list = |op: &str, join: &str| {
            if f.values.is_empty() {
                return Err(Error::Query(format!(
                    "el filtro de «{}» necesita al menos un valor",
                    f.column
                )));
            }
            Ok(format!(
                "({})",
                f.values
                    .iter()
                    .map(|v| format!("{c} {op} {}", lit(v)))
                    .collect::<Vec<_>>()
                    .join(join)
            ))
        };
        let sql = || f.sql.as_deref().unwrap_or("").trim().to_string();
        parts.push(match f.op {
            FilterOp::Eq => format!("{c} = {}", lit(first()?)),
            FilterOp::Ne => format!("{c} != {}", lit(first()?)),
            FilterOp::Gt => format!("{c} > {}", lit(first()?)),
            FilterOp::Ge => format!("{c} >= {}", lit(first()?)),
            FilterOp::Lt => format!("{c} < {}", lit(first()?)),
            FilterOp::Le => format!("{c} <= {}", lit(first()?)),
            FilterOp::Contains => format!("{c} =~ /{}/", re()?),
            FilterOp::NotContains => format!("{c} !~ /{}/", re()?),
            FilterOp::StartsWith => format!("{c} =~ /^{}/", re()?),
            FilterOp::EndsWith => format!("{c} =~ /{}$/", re()?),
            FilterOp::IsEmpty => format!("{c} = ''"),
            FilterOp::NotEmpty => format!("{c} != ''"),
            FilterOp::In => list("=", " OR ")?,
            FilterOp::NotIn => list("!=", " AND ")?,
            FilterOp::IsTrue => format!("{c} = true"),
            FilterOp::IsFalse => format!("{c} = false"),
            FilterOp::Sql => format!("({})", sql()),
            FilterOp::SqlRight => format!("{c} {}", sql()),
            FilterOp::IsNull | FilterOp::NotNull | FilterOp::TrueOrNull | FilterOp::FalseOrNull => {
                return Err(Error::Unsupported(
                    "InfluxQL no compara con valores nulos".into(),
                ))
            }
        });
    }
    insert_where(browse, &parts.join("\n  AND ")).ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })
}

/// The browse query (filtered or not) sorted by the grid's columns:
/// InfluxQL orders only by `time`, so that's the one sort it takes (its
/// direction replaces the browse query's own); any other column is left to
/// the grid.
pub fn sorted_browse(query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    let [k] = sort else {
        return Err(Error::Unsupported(
            "InfluxQL solo ordena por time: se ordenan las filas cargadas".into(),
        ));
    };
    if !k.column.eq_ignore_ascii_case("time") {
        return Err(Error::Unsupported(
            "InfluxQL solo ordena por time: se ordenan las filas cargadas".into(),
        ));
    }
    // The browse query's own `ORDER BY time DESC`, the last one: a filter
    // value comes before it.
    const ORDER: &str = "ORDER BY time";
    let at = query.rfind(ORDER).ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el orden a la consulta de este objeto".into())
    })?;
    let rest = query[at + ORDER.len()..].trim_start();
    let rest = rest
        .strip_prefix("DESC")
        .or_else(|| rest.strip_prefix("ASC"))
        .unwrap_or(rest)
        .trim_start();
    let dir = if k.descending { "DESC" } else { "ASC" };
    Ok(format!(
        "{}{ORDER} {dir}{}{rest}",
        &query[..at],
        if rest.is_empty() { "" } else { " " }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        // read_only_check's statements, one per line.
        let s = "USE telegraf\nSELECT * FROM cpu;\nSHOW MEASUREMENTS;\nselect * into b from a;\nSHOW DATABASES;\nDROP DATABASE x";
        assert_eq!(change_lines(changes(s)), [4, 6]);
        assert_eq!(changes(s).unwrap()[1].keyword, "DROP");
        assert_eq!(
            change_lines(changes("USE telegraf\nSELECT * FROM cpu")),
            Vec::<u32>::new()
        );
    }

    #[test]
    fn sorted_browse_only_by_time() {
        use dbine_driver::{ColumnFilter, FilterOp, SortKey};
        let k = |c: &str, d: bool| SortKey {
            column: c.into(),
            descending: d,
        };
        let q = "SELECT * FROM \"cpu\" ORDER BY time DESC LIMIT 200";
        assert_eq!(sorted_browse(q, &[]).unwrap(), q);
        assert_eq!(
            sorted_browse(q, &[k("time", false)]).unwrap(),
            "SELECT * FROM \"cpu\" ORDER BY time ASC LIMIT 200"
        );
        assert_eq!(sorted_browse(q, &[k("Time", true)]).unwrap(), q);
        // With a filter whose value says ORDER BY time.
        let f = filtered_browse(
            q,
            &[ColumnFilter {
                column: "host".into(),
                op: FilterOp::Eq,
                values: vec![json!("ORDER BY time DESC \"x\"")],
                sql: None,
            }],
        )
        .unwrap();
        assert_eq!(
            sorted_browse(&f, &[k("time", false)]).unwrap(),
            "SELECT * FROM \"cpu\"\nWHERE \"host\" = 'ORDER BY time DESC \"x\"'\nORDER BY time ASC LIMIT 200"
        );
        for sort in [
            vec![k("host", false)],
            vec![k("time", true), k("host", false)],
            vec![k("we\"ird", true)],
        ] {
            assert!(matches!(
                sorted_browse(q, &sort),
                Err(Error::Unsupported(_))
            ));
        }
    }

    #[test]
    fn filtered_browse_in_influxql() {
        use dbine_driver::{ColumnFilter, FilterOp};
        let f = |column: &str, op: FilterOp, values: Vec<J>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        assert_eq!(
            filtered_browse(
                "SELECT * FROM \"cpu\" ORDER BY time DESC LIMIT 200",
                &[
                    f("host", FilterOp::Eq, vec![json!("O'Brien")]),
                    f("usage", FilterOp::Gt, vec![json!(12.5)]),
                    f("path", FilterOp::StartsWith, vec![json!("/var.log")]),
                    f("region", FilterOp::In, vec![json!("a"), json!("b")]),
                    f("time", FilterOp::Ge, vec![json!("2024-01-01T00:00:00Z")]),
                ]
            )
            .unwrap(),
            "SELECT * FROM \"cpu\"\nWHERE \"host\" = 'O\\'Brien'\n  AND \"usage\" > 12.5\n  AND \"path\" =~ /^\\/var\\.log/\n  AND (\"region\" = 'a' OR \"region\" = 'b')\n  AND time >= '2024-01-01T00:00:00Z'\nORDER BY time DESC LIMIT 200"
        );
        assert!(matches!(
            filtered_browse(
                "SELECT * FROM \"cpu\" LIMIT 5",
                &[f("x", FilterOp::IsNull, vec![])]
            ),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn a_backslash_at_the_end_of_a_value_keeps_the_regex_closed() {
        // `\\` before the closing `/` would read as `\` + `\/`, an escaped
        // slash: the regex would never end. The backslash goes as `\x5c`.
        assert_eq!(regex_literal("a\\"), "a\\x5c");
        assert_eq!(regex_literal("a/b.c"), "a\\/b\\.c");
        let f = dbine_driver::ColumnFilter {
            column: "path".into(),
            op: dbine_driver::FilterOp::Contains,
            values: vec![json!("C:\\")],
            sql: None,
        };
        assert_eq!(
            filtered_browse("SELECT * FROM \"m\" LIMIT 5", &[f]).unwrap(),
            "SELECT * FROM \"m\"\nWHERE \"path\" =~ /C:\\x5c/\nLIMIT 5"
        );
    }

    #[test]
    fn single_series_keeps_its_columns() {
        let r = json!({"statement_id":0,"series":[{"name":"cpu","columns":["time","value"],"values":[["2024-01-31T13:45:00Z",1.5]]}]});
        let t = statement_tables(&r);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, ["time", "value"]);
        assert_eq!(t[0].1[0], vec![json!("2024-01-31 13:45:00"), json!(1.5)]);
    }

    #[test]
    fn grouped_series_get_name_and_tags() {
        let r = json!({"series":[
            {"name":"cpu","tags":{"host":"a"},"columns":["time","mean"],"values":[[0,1]]},
            {"name":"cpu","tags":{"host":"b"},"columns":["time","mean"],"values":[[0,2]]}
        ]});
        let t = statement_tables(&r);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].0, ["name", "host", "time", "mean"]);
        assert_eq!(
            t[0].1[1],
            vec![json!("cpu"), json!("b"), json!(0), json!(2)]
        );
    }

    #[test]
    fn schema_from_show_answers() {
        let results = vec![
            json!({"series":[{"name":"measurements","columns":["name"],"values":[["mem"],["cpu"]]}]}),
            json!({"series":[{"name":"cpu","columns":["tagKey"],"values":[["host"],["region"]]}]}),
            json!({"series":[{"name":"cpu","columns":["fieldKey","fieldType"],"values":[["value","float"]]},
                             {"name":"mem","columns":["fieldKey","fieldType"],"values":[["used","integer"]]}]}),
        ];
        let t = schema_tables(&results);
        assert_eq!(
            t.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["cpu", "mem"]
        );
        let cols: Vec<(&str, &str)> = t[0]
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("time", "time"),
                ("host", "tag"),
                ("region", "tag"),
                ("value", "float")
            ]
        );
        assert_eq!(
            t[0].primary_key.as_ref().unwrap().columns,
            ["time", "host", "region"]
        );
        assert_eq!(t[0].columns[1].options["tag"], "true");
        assert_eq!(t[1].primary_key.as_ref().unwrap().columns, ["time"]);
    }

    #[test]
    fn read_only_check() {
        assert_eq!(first_write("SELECT * FROM cpu; SHOW MEASUREMENTS"), None);
        assert_eq!(
            first_write("select * into b from a").as_deref(),
            Some("SELECT … INTO")
        );
        assert_eq!(
            first_write("SHOW DATABASES; DROP DATABASE x").as_deref(),
            Some("DROP")
        );
        assert_eq!(first_write("USE telegraf; SELECT * FROM cpu"), None);
        // `INTO` glued to the previous token still writes.
        for q in [
            "SELECT *INTO b FROM a",
            "SELECT mean(x)INTO b FROM a GROUP BY time(1m)",
            "SELECT \"v\"/**/INTO b FROM a",
        ] {
            assert_eq!(first_write(q).as_deref(), Some("SELECT … INTO"), "{q}");
        }
    }

    #[test]
    fn use_and_errors() {
        assert_eq!(use_target("USE telegraf"), Some(("telegraf".into(), None)));
        assert_eq!(
            use_target("use \"my db\".\"a.rp\""),
            Some(("my db".into(), Some("a.rp".into())))
        );
        assert_eq!(use_target("USEFUL"), None);
        assert_eq!(use_target("USE"), None);
        // `USE` ends at its line, as in the influx CLI.
        let t = "SHOW DATABASES;\nUSE vwh.rp1\n  SHOW MEASUREMENTS\nLIMIT 1";
        let units = dbine_driver::sql::split_script(t, &dbine_driver::ScriptDialect::generic());
        let (head, rest) = use_line(&units[1]);
        assert_eq!(head.as_deref(), Some("USE vwh.rp1"));
        let rest = rest.unwrap();
        assert_eq!(
            (rest.text.as_str(), rest.line, &t[rest.start..rest.end]),
            (
                "SHOW MEASUREMENTS\nLIMIT 1",
                3,
                "SHOW MEASUREMENTS\nLIMIT 1"
            )
        );
        assert_eq!(use_line(&units[0]), (None, None));
        assert_eq!(
            use_line(&dbine_driver::sql::split_script("use x", &Default::default())[0]),
            (Some("use x".into()), None)
        );
        let t = "USE a;\nSHOW DATABASES;\nSELECT * FROM;";
        let base = t.find("SHOW").unwrap();
        // The request was "SHOW DATABASES;\nSELECT * FROM": line 2, char 14.
        let Error::Statement(e) = parse_error(
            "error parsing query: found EOF, expected identifier at line 2, char 14",
            t,
            base,
        ) else {
            panic!()
        };
        assert_eq!((e.line, e.offset), (Some(3), Some(t.len() - 1)));
        assert!(matches!(
            parse_error("database not found: x", t, 0),
            Error::Query(_)
        ));
        assert_eq!(ident("a\"b"), r#""a\"b""#);
    }

    /// (text, start, end, line) of each unit.
    fn placed(s: &str) -> Vec<(String, usize, usize, u32)> {
        units(s)
            .into_iter()
            .map(|u| {
                assert_eq!(s[u.start..u.end], u.text, "{u:?}");
                (u.text, u.start, u.end, u.line)
            })
            .collect()
    }

    #[test]
    fn a_use_line_is_a_unit_of_its_own() {
        // The audit's scripts.
        assert_eq!(placed("SHOW DATABASES;\nSHOW MEASUREMENTS;").len(), 2);
        assert_eq!(
            placed("USE mydb\nSHOW MEASUREMENTS;"),
            [
                ("USE mydb".into(), 0, 8, 1),
                ("SHOW MEASUREMENTS".into(), 9, 26, 2)
            ]
        );
        // Three statements and two USE lines, a multi-line statement,
        // `;` in strings, comments and blank lines before a statement
        // (not part of it), CRLF.
        let s = "-- head\r\n\r\nuse \"my db\".\"a.rp\"\r\nSELECT * FROM cpu\r\n  WHERE host = 'a;b';\r\n/* x; */ SHOW TAG KEYS;\r\nUSE other;\r\nSELECT \"v;w\" FROM m";
        assert_eq!(
            placed(s),
            [
                ("use \"my db\".\"a.rp\"".into(), 11, 29, 3),
                (
                    "SELECT * FROM cpu\r\n  WHERE host = 'a;b'".into(),
                    31,
                    70,
                    4
                ),
                ("SHOW TAG KEYS".into(), 82, 95, 6),
                ("USE other".into(), 98, 107, 7),
                ("SELECT \"v;w\" FROM m".into(), 110, 129, 8),
            ]
        );
        // Not a USE line: the statement stays whole (the server says why).
        assert_eq!(placed("USE a b\nSHOW DATABASES;").len(), 1);
        assert_eq!(placed("USEFUL;\nSHOW DATABASES;").len(), 2);
        // Each unit alone is cut the same.
        for u in units(s) {
            assert_eq!(units(&u.text).len(), 1);
        }
    }

    #[test]
    fn comments_after_a_use_line_are_not_the_next_statement() {
        // The statement under it starts at its first code line.
        assert_eq!(
            placed("USE mydb\n-- cpu\n/* load */\n\nSELECT * FROM cpu"),
            [
                ("USE mydb".into(), 0, 8, 1),
                ("SELECT * FROM cpu".into(), 28, 45, 5)
            ]
        );
        // A USE after a comment is a USE too, not text sent to the server.
        let s = "USE a\r\n-- c\r\nUSE b.rp\r\nSELECT 1";
        assert_eq!(
            placed(s),
            [
                ("USE a".into(), 0, 5, 1),
                ("USE b.rp".into(), 13, 21, 3),
                ("SELECT 1".into(), 23, 31, 4)
            ]
        );
        assert_eq!(
            units(s)
                .iter()
                .map(|u| use_target(&u.text))
                .collect::<Vec<_>>(),
            [
                Some(("a".into(), None)),
                Some(("b".into(), Some("rp".into()))),
                None
            ]
        );
        // Only comments after it: the USE alone.
        assert_eq!(placed("USE a\n-- done\n"), [("USE a".into(), 0, 5, 1)]);
    }

    #[test]
    fn deletes_points_by_time_and_tags() {
        let keys = vec![
            vec![
                ("time".into(), json!("2024-01-31T13:45:00Z")),
                ("host".into(), json!("O'Brien")),
                ("region".into(), J::Null),
            ],
            vec![("time".into(), json!(1706708700000000000_i64))],
        ];
        assert_eq!(
            delete_script("cpu", &keys).unwrap(),
            "DELETE FROM \"cpu\" WHERE time = '2024-01-31T13:45:00Z' AND \"host\" = 'O\\'Brien' AND \"region\" = '';\n\
             DELETE FROM \"cpu\" WHERE time = 1706708700000000000;"
        );
        assert!(matches!(
            delete_script("cpu", &[vec![("host".into(), json!("a"))]]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            delete_script("cpu", &[vec![("time".into(), J::Null)]]),
            Err(Error::Unsupported(_))
        ));
    }
}
