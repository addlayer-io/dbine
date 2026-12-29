//! Elasticsearch and OpenSearch over their REST API (plain reqwest).
//!
//! The editor speaks the Kibana Dev Tools console syntax (see [`console`]):
//! `GET /index/_search` plus a JSON body, several requests per script, and
//! `SELECT` / `SHOW` / `DESCRIBE` statements that go to the SQL endpoint.
//! The explorer lists indices, aliases and data streams right under the
//! connection (a cluster has no level in between).
//!
//! [`console`], [`json`], [`flatten`] and [`http`] are public because the
//! Solr driver reuses them.

mod backup;
pub mod console;
pub mod ddl;
pub mod flatten;
mod functions;
pub mod http;
mod jobs;
pub mod json;
mod monitor;
mod objects_page;
mod permissions;
pub mod plan;
mod processes;
mod profiler;
mod rename;
mod scheduler;
mod security;
mod settings;
mod stats;
pub mod steps;
mod sync;
pub mod tls;
mod top_statements;
mod transfer;
mod value_search;
mod vector_search;
pub mod vectors;

use base64::Engine;
use console::{Command, Request};
use dbine_driver::{
    async_trait, kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject,
    DdlParts, DesignerSpec, Driver, DriverInfo, Error, Family, Field, FieldKind, Language,
    MonitorSnapshot, ObjectKindInfo, ObjectRef, QueryOutcome, Result, ResultColumn, ScriptError,
    Session, TableSchema, TlsLevel, TlsSupport,
};
use json::J;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use steps::Step;

pub const KIND_ALIAS: &str = "alias";

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![
        Arc::new(Es::new(Flavor::Elastic)),
        Arc::new(Es::new(Flavor::OpenSearch)),
        Arc::new(Es::new(Flavor::OpenDistro)),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Elastic,
    OpenSearch,
    /// Open Distro for Elasticsearch: Elasticsearch OSS 7.10 plus AWS's
    /// plugins under `/_opendistro/…` (SQL, ISM, k-NN, security). No
    /// data streams, no `flat_object`; the rest is OpenSearch 1.x.
    OpenDistro,
}

impl Flavor {
    /// OpenSearch-style mappings and settings (knn_vector, index.knn).
    pub(crate) fn opensearch(self) -> bool {
        self != Flavor::Elastic
    }

    /// The engine's name, for messages.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Flavor::Elastic => "Elasticsearch",
            Flavor::OpenSearch => "OpenSearch",
            Flavor::OpenDistro => "Open Distro",
        }
    }

    /// The vector field type of its mappings.
    pub(crate) fn vector_type(self) -> &'static str {
        match self {
            Flavor::Elastic => "dense_vector",
            _ => "knn_vector",
        }
    }
}

struct Es {
    info: DriverInfo,
    /// OpenSearch-style mappings and settings (knn_vector, index.knn):
    /// OpenSearch and Open Distro.
    opensearch: bool,
    flavor: Flavor,
}

impl Es {
    fn security_api(&self) -> security::Api {
        match self.flavor {
            Flavor::Elastic => security::Api::Elastic,
            Flavor::OpenSearch => security::OPENSEARCH,
            Flavor::OpenDistro => security::OPENDISTRO,
        }
    }

    fn new(flavor: Flavor) -> Self {
        let opensearch = flavor != Flavor::Elastic;
        let mut fields = vec![
            Field::host().placeholder("localhost o https://mi-cluster:9200").help(
                "Nombre del servidor o URL completa. Si la URL no trae puerto, se usa el del campo Puerto.",
            ),
            Field::port().default_value("9200").help("En Elastic Cloud es 443 (DBine lo usa solo si queda 9200)."),
            Field::username(),
            Field::password(),
            Field::new("api_key", "API key", FieldKind::Password)
                .secret()
                .help("Clave codificada en Base64 (id:api_key). Si se completa, reemplaza al usuario y la contraseña."),
        ];
        if !opensearch {
            fields.push(
                Field::new("cloud_id", "Cloud ID", FieldKind::Text)
                    .placeholder("mi-deployment:ZXUtd2VzdC0x…")
                    .help("Elastic Cloud: si se completa, reemplaza al servidor y al puerto."),
            );
        }
        fields.extend(tls_fields());
        fields.extend([
            Field::new(
                "show_system",
                "Mostrar índices del sistema",
                FieldKind::Bool,
            )
            .help("Incluye los índices, alias y data streams que empiezan con punto.")
            .advanced(),
            Field::read_only(),
        ]);
        let (id, name) = match flavor {
            Flavor::Elastic => ("elasticsearch", "Elasticsearch"),
            Flavor::OpenSearch => ("opensearch", "OpenSearch"),
            Flavor::OpenDistro => ("opendistro", "Open Distro for Elasticsearch"),
        };
        let mut object_kinds = vec![
            ObjectKindInfo::new(kinds::INDEX, "Índices", true, true, true),
            ObjectKindInfo::new(KIND_ALIAS, "Alias", true, true, true),
        ];
        if flavor != Flavor::OpenDistro {
            object_kinds.push(ObjectKindInfo::new(
                kinds::STREAM,
                "Data streams",
                true,
                true,
                true,
            ));
        }
        Self {
            info: DriverInfo {
                tls: TlsSupport::Configurable,
                tls_port: None,
                id,
                name,
                family: Family::Search,
                language: Language::Json,
                dialect: "",
                default_port: 9200,
                fields,
                databases_label: "",
                has_schemas: false,
                object_kinds,
            },
            opensearch,
            flavor,
        }
    }
}

/// The TLS options, by the Elastic Stack's names (Beats, Logstash:
/// `protocol`, `ssl.verification_mode`, `ssl.certificate_authorities`).
/// Saved connections from before them: `encrypt` gives https, `trust`
/// doesn't verify (an https URL typed in the host too).
pub fn tls_fields() -> Vec<Field> {
    vec![
        Field::tls_mode(
            "protocol",
            "protocol",
            &[
                ("http", "http", TlsLevel::Off),
                ("https", "https", TlsLevel::VerifyFull),
            ],
            "https",
            ["http", "http", "https", "https"],
        )
        .help("Una URL escrita en el servidor usa su propio esquema (http:// o https://)."),
        Field::tls_verify(
            "verification_mode",
            "ssl.verification_mode",
            &[
                ("full", "full", TlsLevel::VerifyFull),
                ("certificate", "certificate", TlsLevel::VerifyCa),
                ("none", "none", TlsLevel::Unverified),
            ],
            "full",
            ["full", "none", "full", "none"],
        ),
        Field::tls_ca_file("certificate_authorities", "ssl.certificate_authorities")
            .ca_required_at(&[TlsLevel::VerifyCa]),
    ]
}

/// Elastic Cloud deployments only answer on 443 (and 9243), over HTTPS; the
/// form's default 9200 would just time out. A cloud host with no port of its
/// own and the default one goes to `https://host:443`.
fn elastic_cloud_url(cfg: &ConnectionConfig) -> Option<String> {
    const CLOUD: [&str; 4] = [
        ".elastic-cloud.com",
        ".cloud.es.io",
        ".found.io",
        ".elastic.cloud",
    ];
    let host = cfg.host.trim().trim_end_matches('/');
    let rest = host.split_once("://").map_or(host, |(_, r)| r);
    let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let name = authority.to_ascii_lowercase();
    let cloud = CLOUD.iter().any(|d| name.ends_with(d));
    if !cloud || authority.contains(':') || !(cfg.port == 0 || cfg.port == 9200) {
        return None;
    }
    let path = if path.is_empty() {
        String::new()
    } else {
        format!("/{path}")
    };
    Some(format!("https://{authority}:443{path}"))
}

/// `https://<es-uuid>.<domain>[:port]` from an Elastic Cloud ID
/// (`name:base64(domain$es_uuid$kibana_uuid)`).
pub fn cloud_id_url(cloud_id: &str) -> Option<String> {
    let encoded = cloud_id
        .rsplit_once(':')
        .map_or(cloud_id, |(_, b)| b)
        .trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .or_else(|_| {
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded.trim_end_matches('='))
        })
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let mut parts = decoded.split('$');
    let domain = parts.next()?.trim_end_matches('/');
    let es = parts.next().filter(|s| !s.is_empty())?;
    let (host, port) = domain
        .split_once(':')
        .map_or((domain, None), |(h, p)| (h, Some(p)));
    Some(match port {
        Some(p) => format!("https://{es}.{host}:{p}"),
        None => format!("https://{es}.{host}"),
    })
}

/// An Elasticsearch / OpenSearch error body as one line:
/// `type: reason (caused by: …)`.
/// The error type of an error response (`index_not_found_exception`…),
/// or its HTTP status when the body has none: the error's code.
fn es_error_code(status: u16, body: &str) -> String {
    J::parse(body)
        .ok()
        .and_then(|j| {
            j.at(&["error", "type"])
                .and_then(J::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("HTTP {status}"))
}

/// `line N:M` of a SQL error message: where in the statement the server
/// found the problem (1-based line and column).
fn sql_position(msg: &str) -> Option<(u32, u32)> {
    msg.match_indices("line ").find_map(|(i, _)| {
        let rest = &msg[i + 5..];
        let (l, rest) = rest.split_once(':')?;
        let c: String = rest.chars().take_while(char::is_ascii_digit).collect();
        Some((l.parse().ok().filter(|l| *l > 0)?, c.parse().ok()?))
    })
}

pub fn es_error_message(status: u16, body: &str) -> String {
    let fallback = || format!("HTTP {status}: {}", http::clip(body.trim(), 500));
    let Ok(j) = J::parse(body) else {
        return fallback();
    };
    let Some(e) = j.get("error") else {
        return fallback();
    };
    if let Some(s) = e.as_str() {
        return s.to_string();
    }
    let ty = e.get("type").and_then(J::as_str).unwrap_or("error");
    let reason = e.get("reason").map(J::text).unwrap_or_default();
    let mut msg = format!("{ty}: {reason}");
    let caused = e.at(&["caused_by", "reason"]).map(J::text);
    if let Some(c) = caused.filter(|c| !c.is_empty() && *c != reason) {
        msg.push_str(&format!(" (causa: {c})"));
    }
    if let Some(d) = e
        .get("details")
        .map(J::text)
        .filter(|d| !d.is_empty() && *d != reason)
    {
        msg.push_str(&format!(" — {d}"));
    }
    msg
}

/// Endpoints that only read and accept POST. `/_plugins/…` and
/// `/_opendistro/…` prefixes are skipped before checking.
const READ_POST_ENDPOINTS: &[&str] = &[
    "_search",
    "_count",
    "_msearch",
    "_sql",
    "_mget",
    "_field_caps",
    "_validate",
    "_explain",
    "_async_search",
];

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each request read-only mode refuses
/// ([`read_only_allows`]) and each SQL statement that isn't a read
/// ([`sql_reads`]: OpenSearch's SQL can delete). `None` when the console
/// doesn't parse.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    let cmds = console::parse_located(text).ok()?;
    Some(
        cmds.iter()
            .filter(|c| match &c.command {
                console::Command::Http(r) => !read_only_allows(r),
                console::Command::Sql(s) => !sql_reads(s),
            })
            .map(console::Located::change)
            .collect(),
    )
}

/// SQL that only reads: `SELECT`, `WITH`, `SHOW`, `DESCRIBE` / `DESC` and
/// `EXPLAIN`, comments and opening parentheses aside. OpenSearch's SQL also
/// takes `DELETE` when the cluster allows it.
pub fn sql_reads(stmt: &str) -> bool {
    let code =
        dbine_driver::sql::strip_comments(stmt, &dbine_driver::ScriptDialect::generic(), false);
    let word: String = code
        .trim_start_matches(|c: char| c.is_whitespace() || c == '(')
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        word.as_str(),
        "select" | "with" | "show" | "describe" | "desc" | "explain"
    )
}

/// Whether a request is allowed on a read-only connection: GET and HEAD
/// always, POST only to the read endpoints. A `_sql` request only with a
/// query that reads ([`sql_reads`]), or none (a cursor's next page).
pub fn read_only_allows(req: &Request) -> bool {
    match req.method.as_str() {
        "GET" | "HEAD" => true,
        "POST" => req
            .segments()
            .into_iter()
            .find(|s| s.starts_with('_') && *s != "_plugins" && *s != "_opendistro")
            .is_some_and(|s| {
                READ_POST_ENDPOINTS.contains(&s) && (s != "_sql" || sql_body_reads(req))
            }),
        _ => false,
    }
}

/// A `_sql` request's body: its `query` reads, or it has none (a cursor).
/// A body that isn't JSON can't be told: refused.
fn sql_body_reads(req: &Request) -> bool {
    let Some(body) = req.body.as_deref().filter(|b| !b.trim().is_empty()) else {
        return true;
    };
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(v) => match v.get("query") {
            None => true,
            Some(q) => q.as_str().is_some_and(sql_reads),
        },
        Err(_) => false,
    }
}

/// A run with nothing to keep (`max_rows` 0, no sink): the app's count on
/// click, which only wants each result's total.
fn counts_only(max_rows: usize, out: &QueryOutcome) -> bool {
    max_rows == 0 && out.sink.is_none()
}

/// The index (or pattern) a single-index SQL read is `FROM`, and its
/// top-level `LIMIT`; `None` for anything else (a subquery, several
/// indices, `TOP`, a name that needs escaping in a URL).
fn sql_count_target(stmt: &str) -> Option<(String, Option<u64>)> {
    use dbine_driver::sql::TokenKind;
    let stmt = stmt.trim().trim_end_matches(';').trim_end();
    let toks = dbine_driver::sql::name_tokens(stmt, &dbine_driver::ScriptDialect::generic());
    let word = |i: usize, w: &str| {
        toks.get(i)
            .is_some_and(|t| t.kind == TokenKind::Name && t.text.eq_ignore_ascii_case(w))
    };
    if !word(0, "select") {
        return None;
    }
    let mut depth = 0i32;
    let mut index = None;
    let mut limit = None;
    for (i, t) in toks.iter().enumerate() {
        match (t.kind, t.text) {
            (TokenKind::Punct, "(") => depth += 1,
            (TokenKind::Punct, ")") => depth -= 1,
            _ if depth != 0 => {}
            _ if word(i, "top") => return None,
            _ if index.is_none() && word(i, "from") => {
                let at = toks.get(i + 1)?.start;
                let raw = stmt[at..].split_whitespace().next()?;
                let name = match raw.strip_prefix('"') {
                    Some(q) => q.strip_suffix('"')?,
                    None => raw,
                };
                let plain = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_-.*".contains(c));
                if !plain {
                    return None;
                }
                index = Some(name.to_string());
            }
            _ if word(i, "limit") => {
                limit = Some(toks.get(i + 1)?.text.parse::<u64>().ok()?);
            }
            _ => {}
        }
    }
    Some((index?, limit))
}

/// `_bulk` answers 200 even when items fail (`"errors": true`): how many
/// failed and the first reason.
pub fn bulk_failure(resp: &J) -> Option<String> {
    if resp.get("errors").and_then(J::as_bool) != Some(true) {
        return None;
    }
    let items = resp.get("items").and_then(J::as_arr).unwrap_or(&[]);
    let errors: Vec<&J> = items
        .iter()
        .filter_map(|i| i.as_obj()?.first()?.1.get("error"))
        .collect();
    let first = errors
        .first()
        .map(|e| es_error_message(400, &J::Obj(vec![("error".into(), (*e).clone())]).compact()));
    Some(format!(
        "_bulk: fallaron {} de {} operaciones. Primera: {}",
        errors.len(),
        items.len(),
        first.unwrap_or_default()
    ))
}

static OPAQUE_SEQ: AtomicU64 = AtomicU64::new(0);

fn new_opaque_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "dbine-{}-{nanos:x}-{}",
        std::process::id(),
        OPAQUE_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

#[async_trait]
impl Driver for Es {
    fn info(&self) -> &DriverInfo {
        &self.info
    }

    /// As Kibana's console: a failed request doesn't stop the script (the tab's
    /// toggle overrides it).
    fn script_defaults(&self) -> dbine_driver::ScriptDefaults {
        dbine_driver::ScriptDefaults {
            continue_on_error: true,
            ..dbine_driver::ScriptDefaults::for_language(self.info().language)
        }
    }

    /// One unit per request (its method line and JSON / NDJSON body) or SQL
    /// statement, numbered as `execute` numbers them (see
    /// [`console::split`]).
    fn split_script(&self, text: &str) -> Vec<dbine_driver::ScriptStatement> {
        console::split(text)
    }

    fn supports_explain(&self) -> bool {
        true
    }

    fn supports_profiler(&self) -> bool {
        true
    }

    /// `_bulk` NDJSON sent directly (see `transfer.rs`).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// A cluster has no level between it and its indices: no databases to
    /// create or drop, and no foreign keys.
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            top_statements: top_statements::support(self.flavor),
            monitor: true,
            processes: true,
            cancel_query: true,
            // Transforms, watches and snapshot policies, or transforms,
            // monitors and snapshot policies (see `jobs`), managed whole
            // (see `scheduler`).
            jobs: true,
            scheduler: true,
            // dense_vector / knn_vector fields and their ANN indexes (see
            // `vectors`).
            vectors: true,
            // Cluster and node settings, plugins (see `settings`).
            server_settings: true,
            ..Capabilities::default()
        }
    }

    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer(self.flavor))
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        let mut t = ddl::templates(self.opensearch);
        if self.flavor == Flavor::OpenDistro {
            t.retain(|t| t.kind != kinds::STREAM);
            for x in &mut t {
                x.template = x.template.replace("/_plugins/", "/_opendistro/");
            }
        }
        t
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::index_ddl(table, parts, self.flavor)
    }

    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        Some(security::spec(self.security_api()))
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        security::script(self.security_api(), action)
    }

    /// `PUT /_cluster/settings` per setting (see [`settings`]).
    fn supports_settings_script(&self) -> bool {
        true
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::settings::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(self.flavor, changes)
    }

    /// Snapshots in a registered repository (the same API in all three).
    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        Some(backup::spec())
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(action)
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes, self.flavor)
    }

    /// Indices by copy (`_clone`) and aliases (see [`rename`]).
    fn rename_spec(&self) -> Option<dbine_driver::rename::RenameSpec> {
        Some(rename::spec())
    }

    fn rename_script(
        &self,
        req: &dbine_driver::rename::RenameRequest,
    ) -> Result<dbine_driver::SyncScript> {
        rename::script(req)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        ddl::bulk_script(target, columns, rows)
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        ddl::update_script(target, changes)
    }

    /// Bit vectors packed and byte vectors as integers by the columns'
    /// types (the session also packs bit vectors by the mapping when it
    /// runs an untyped script, but a script copied out needs them packed).
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        ddl::bulk_script_typed(target, columns, rows)
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        ddl::update_script_typed(target, changes, types)
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        ddl::delete_script(target, keys)
    }

    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        ddl::filtered_browse(browse, filters)
    }

    fn sorted_browse(&self, query: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
        ddl::sorted_browse(query, sort, self.opensearch)
    }

    /// The k-NN search of the flavor (see [`vector_search`]).
    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        Some(vector_search::spec(self.flavor))
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vector_search::search(self.flavor, target, req)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        _database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let fields = tls_fields();
        // Elastic Cloud is always https, with the connection's
        // verification options.
        let (base, tls) = match cfg.option("cloud_id").filter(|_| !self.opensearch) {
            Some(id) => {
                let url = cloud_id_url(id)
                    .ok_or_else(|| Error::Connect("El Cloud ID no es válido.".into()))?;
                let tls = tls::HttpTls::new(cfg, &fields, Some(true))?;
                (url, tls)
            }
            None => match elastic_cloud_url(cfg) {
                Some(url) => {
                    let tls = tls::HttpTls::new(cfg, &fields, Some(true))?;
                    (tls.url(url), tls)
                }
                None => {
                    let tls = http::tls_for(cfg, &fields)?;
                    (http::base_url(cfg, 9200, &tls), tls)
                }
            },
        };
        let auth = match cfg.option("api_key") {
            Some(k) => http::Auth::Token("ApiKey", k),
            None => http::auth_from(cfg),
        };
        let client = http::client(&tls, auth)?;
        let (status, body) = http::send(
            client
                .get(format!("{base}/"))
                .timeout(Duration::from_secs(20)),
        )
        .await
        .map_err(|e| tls.explain(e))?;
        if status == 401 || status == 403 {
            return Err(Error::AuthFailed(es_error_message(status, &body)));
        }
        if status >= 400 {
            return Err(Error::Connect(es_error_message(status, &body)));
        }
        let root = J::parse(&body).map_err(|_| {
            Error::Connect(format!(
                "El servidor no respondió como Elasticsearch: {}",
                http::clip(&body, 200)
            ))
        })?;
        let number = root
            .at(&["version", "number"])
            .map(J::text)
            .unwrap_or_default();
        let is_os = root.at(&["version", "distribution"]).and_then(J::as_str) == Some("opensearch");
        let version = match (is_os, self.flavor) {
            (true, _) => format!("OpenSearch {number}"),
            (false, Flavor::OpenDistro) => {
                format!("Open Distro for Elasticsearch (Elasticsearch {number})")
            }
            (false, _) => format!("Elasticsearch {number}"),
        };
        Ok(Box::new(EsSession {
            tls_pin: tls.pin_seen(),
            client,
            base,
            read_only: cfg.read_only,
            show_system: cfg
                .option("show_system")
                .is_some_and(|v| v == "true" || v == "1"),
            opensearch: is_os || self.opensearch,
            opendistro: !is_os && self.flavor == Flavor::OpenDistro,
            version,
            opaque_id: new_opaque_id(),
            profiler: None,
            interrupted: Arc::default(),
            vector_fields: Default::default(),
        }))
    }
}

struct EsSession {
    /// The certificate accepted on trust, to pin (`Session::tls_pin_seen`).
    tls_pin: Option<String>,
    client: reqwest::Client,
    base: String,
    read_only: bool,
    show_system: bool,
    opensearch: bool,
    /// SQL under `/_opendistro/_sql` instead of `/_plugins/_sql`.
    opendistro: bool,
    version: String,
    /// Sent as `X-Opaque-Id` so the interrupter can find our tasks.
    opaque_id: String,
    /// The running profiler, if any.
    profiler: Option<profiler::State>,
    /// Set by the interrupter: a cancelled task fails its request with an
    /// ordinary HTTP error, so `execute` turns it into a cancel and runs
    /// nothing more, even on a run that continues on errors.
    interrupted: Arc<AtomicBool>,
    /// The vector fields (dotted paths) of each index whose mapping was
    /// read to mark the vector columns of search hits or to pack the bit
    /// vectors of a write; cleared by any request that may change a mapping.
    vector_fields: std::sync::Mutex<HashMap<String, Vec<(String, vectors::VecType)>>>,
}

/// Indices whose mappings one search asks for, at most.
const MAX_HIT_INDICES: usize = 50;

/// The concrete indices the hits (or `_mget` docs) of a response come from.
fn hit_indices(resp: &J) -> Vec<String> {
    fn push<'a>(r: &'a J, hits: &mut Vec<&'a J>) {
        hits.extend(r.at(&["hits", "hits"]).and_then(J::as_arr).unwrap_or(&[]));
        hits.extend(r.get("docs").and_then(J::as_arr).unwrap_or(&[]));
    }
    let mut hits: Vec<&J> = Vec::new();
    push(resp, &mut hits);
    for r in resp.get("responses").and_then(J::as_arr).unwrap_or(&[]) {
        push(r, &mut hits);
    }
    let mut out: Vec<String> = Vec::new();
    for h in hits {
        if let Some(i) = h.get("_index").and_then(J::as_str) {
            if !out.iter().any(|x| x == i) && out.len() < MAX_HIT_INDICES {
                out.push(i.to_string());
            }
        }
    }
    out
}

/// The fields of each index in `asked` from a `_mapping` reply (keyed by
/// concrete index): a name asked alone that isn't a key (an alias, a data
/// stream) gets the fields of every index the reply has. The reply's own
/// indices are listed too.
fn mapping_fields_of(m: &J, asked: &[String]) -> Vec<(String, Vec<(String, vectors::VecType)>)> {
    let mut out: Vec<(String, Vec<(String, vectors::VecType)>)> = Vec::new();
    for (name, idx) in m.as_obj().into_iter().flatten() {
        out.push((
            name.clone(),
            vectors::mapping_vectors(idx.get("mappings").unwrap_or(&J::Null)),
        ));
    }
    for a in asked {
        if out.iter().any(|(n, _)| n == a) {
            continue;
        }
        let mut fields: Vec<(String, vectors::VecType)> = Vec::new();
        if asked.len() == 1 {
            for (_, f) in &out {
                for (n, t) in f {
                    if !fields.iter().any(|(x, _)| x == n) {
                        fields.push((n.clone(), t.clone()));
                    }
                }
            }
        }
        out.push((a.clone(), fields));
    }
    out
}

/// Whether a search filters `_source` itself (`"_source": false`, a list,
/// includes / excludes, `_source*` URL parameters): vectors missing from
/// its hits are then its own choice.
fn source_filtered(body: Option<&J>, path: &str) -> bool {
    let in_url = path
        .split_once('?')
        .is_some_and(|(_, q)| q.split('&').any(|kv| kv.starts_with("_source")));
    in_url
        || !matches!(
            body.and_then(|b| b.get("_source")),
            None | Some(J::Bool(true))
        )
}

/// A single document read by id: `GET /<index>/_doc/<id>` (its `_index`,
/// `_id` and source fields) or `GET /<index>/_source/<id>` (its source),
/// with the index whose mapping types it.
fn single_doc(req: &Request, resp: &J) -> Option<(String, json::Obj)> {
    if req.method != "GET" {
        return None;
    }
    let segs = req.segments();
    match segs.as_slice() {
        [_, "_doc", _] if resp.get("found").and_then(J::as_bool) == Some(true) => {
            let index = resp.get("_index")?.as_str()?.to_string();
            let mut doc = flatten::hit_doc(resp);
            doc.retain(|(k, v)| k != "_score" || !matches!(v, J::Null));
            Some((index, doc))
        }
        [index, "_source", _] if !index.starts_with('_') => {
            Some((index.to_string(), resp.as_obj()?.clone()))
        }
        _ => None,
    }
}

fn rcol(name: &str, ty: &str) -> ResultColumn {
    ResultColumn {
        name: name.to_string(),
        type_name: ty.to_string(),
        vector: None,
    }
}

impl EsSession {
    /// The server's flavor (an Elasticsearch connection may reach an
    /// OpenSearch server).
    fn flavor(&self) -> Flavor {
        if self.opendistro {
            Flavor::OpenDistro
        } else if self.opensearch {
            Flavor::OpenSearch
        } else {
            Flavor::Elastic
        }
    }

    fn request(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET);
        self.client
            .request(m, format!("{}{path}", self.base))
            .header("X-Opaque-Id", &self.opaque_id)
    }

    /// Send, failing with the server's error on a 4xx/5xx.
    async fn call(&self, rb: reqwest::RequestBuilder) -> Result<String> {
        let (status, body) = http::send(rb).await?;
        if status >= 400 {
            return Err(Error::Query(es_error_message(status, &body)));
        }
        Ok(body)
    }

    async fn get_json(&self, path: &str) -> Result<J> {
        let body = self.call(self.request("GET", path)).await?;
        J::parse(&body).map_err(|e| Error::Query(format!("Respuesta inesperada del servidor: {e}")))
    }

    fn visible(&self, name: &str) -> bool {
        self.show_system || !name.starts_with('.')
    }

    /// Elasticsearch 9.2+ leaves vectors out of `_source` of new indices
    /// (`index.mapping.exclude_source_vectors`) unless a search asks for
    /// them with `"_source": {"exclude_vectors": false}`, an option older
    /// servers refuse.
    fn excludes_vectors(&self) -> bool {
        self.flavor() == Flavor::Elastic
            && self.version.chars().any(|c| c.is_ascii_digit())
            && dbine_driver::functions::version_at_least(&self.version, "9.2")
    }

    /// `term`, `wildcard` and `prefix` take `case_insensitive`: Elasticsearch
    /// 7.10+ (Open Distro reports its Elasticsearch version) and OpenSearch.
    fn case_insensitive_queries(&self) -> bool {
        self.flavor() == Flavor::OpenSearch
            || !self.version.chars().any(|c| c.is_ascii_digit())
            || dbine_driver::functions::version_at_least(&self.version, "7.10")
    }

    /// Elasticsearch 7, whose `dense_vector` has no `index` parameter.
    fn before_8(&self) -> bool {
        self.flavor() == Flavor::Elastic
            && self.version.chars().any(|c| c.is_ascii_digit())
            && !dbine_driver::functions::version_at_least(&self.version, "8.0")
    }

    /// The server is OpenSearch, at `min` or later and before `below`.
    fn opensearch_in(&self, min: &str, below: Option<&str>) -> bool {
        use dbine_driver::functions::version_at_least as at_least;
        self.flavor() == Flavor::OpenSearch
            && self.version.chars().any(|c| c.is_ascii_digit())
            && at_least(&self.version, min)
            && below.is_none_or(|b| !at_least(&self.version, b))
    }

    /// OpenSearch's default k-NN engine by version, for the vector fields
    /// a request maps (an index's creation, `_mapping`, a template). On
    /// 2.18 the default, Faiss, has no cosine (it has from 2.19): a cosine
    /// HNSW field that names no engine gets Lucene, and the user is told.
    /// From 3.0 no new index takes NMSLIB, the only engine with L1 and L∞:
    /// creating one that names it is refused with what to choose instead.
    /// `Some`: the body to send.
    fn knn_engines(&self, req: &Request, out: &mut QueryOutcome) -> Result<Option<String>> {
        let Some(body) = req.body.as_deref() else {
            return Ok(None);
        };
        if self.flavor() != Flavor::OpenSearch || !matches!(req.method.as_str(), "PUT" | "POST") {
            return Ok(None);
        }
        let segs = req.segments();
        let creates = segs.len() == 1 && !segs[0].starts_with('_');
        let maps = creates
            || (segs.len() == 2 && matches!(segs[1], "_mapping" | "_mappings"))
            || matches!(
                segs.first(),
                Some(&("_index_template" | "_template" | "_component_template"))
            );
        if creates && self.opensearch_in("3.0", None) {
            let fields = vectors::nmslib_fields(body);
            if !fields.is_empty() {
                return Err(Error::Query(format!(
                    "OpenSearch 3 no crea índices con el motor NMSLIB, el único con las distancias L1 y L∞. Campos que lo usan: {}. Elegí otro motor (Faiss o Lucene), con L2, coseno o producto interno.",
                    fields.join(", ")
                )));
            }
        }
        if maps && self.opensearch_in("2.18", Some("2.19")) {
            if let Some((body, fields)) = vectors::cosine_on_lucene(body) {
                out.info(format!(
                    "En OpenSearch 2.18, Faiss (el motor por defecto) no tiene la distancia coseno, así que el índice vectorial por coseno usa Lucene. Campos: {}.",
                    fields.join(", ")
                ));
                return Ok(Some(body));
            }
        }
        Ok(None)
    }

    /// The vector fields of each of `indices`, from their mappings (read
    /// once, until a request may change them). One `_mapping` request for
    /// all of them, and one per index when it fails, so an index that
    /// can't be read (no privilege) marks nothing only for itself. A name
    /// asked alone that isn't an index (an alias, a data stream) gets the
    /// fields of the indices it reaches.
    async fn index_vectors(&self, indices: &[String]) -> Vec<Vec<(String, vectors::VecType)>> {
        let missing: Vec<String> = {
            let cache = self.vector_fields.lock().unwrap_or_else(|e| e.into_inner());
            indices
                .iter()
                .filter(|i| !cache.contains_key(*i))
                .cloned()
                .collect()
        };
        if !missing.is_empty() {
            let mut found: Vec<(String, Vec<(String, vectors::VecType)>)> = Vec::new();
            let path = missing
                .iter()
                .map(|i| ddl::path_segment(i))
                .collect::<Vec<_>>()
                .join(",");
            match self
                .get_json(&format!("/{path}/_mapping?ignore_unavailable=true"))
                .await
            {
                Ok(m) => found.extend(mapping_fields_of(&m, &missing)),
                Err(_) if missing.len() > 1 => {
                    for i in &missing {
                        let asked = std::slice::from_ref(i);
                        match self
                            .get_json(&format!("/{}/_mapping", ddl::path_segment(i)))
                            .await
                        {
                            Ok(m) => found.extend(mapping_fields_of(&m, asked)),
                            Err(_) => found.push((i.clone(), Vec::new())),
                        }
                    }
                }
                // Unreadable: nothing to mark, and not asked again until
                // the cache is cleared.
                Err(_) => found.push((missing[0].clone(), Vec::new())),
            }
            let mut cache = self.vector_fields.lock().unwrap_or_else(|e| e.into_inner());
            for (name, fields) in found {
                cache.insert(name, fields);
            }
        }
        let cache = self.vector_fields.lock().unwrap_or_else(|e| e.into_inner());
        indices
            .iter()
            .map(|i| cache.get(i).cloned().unwrap_or_default())
            .collect()
    }

    /// The top-level vector fields of `indices` (the columns of their
    /// documents), merged: indices that disagree on a field's dimension
    /// give a vector of no fixed length.
    async fn doc_vectors(&self, indices: &[String]) -> Vec<(String, vectors::VecType)> {
        let mut out: Vec<(String, vectors::VecType)> = Vec::new();
        for fields in self.index_vectors(indices).await {
            for (n, t) in fields.into_iter().filter(|(n, _)| !n.contains('.')) {
                match out.iter_mut().find(|(o, _)| *o == n) {
                    None => out.push((n, t)),
                    Some((_, o)) if o.dims != t.dims => {
                        o.dims = None;
                        o.type_name = o.spelling();
                    }
                    Some(_) => {}
                }
            }
        }
        out
    }

    /// The top-level vector fields of the indices `resp`'s hits come from.
    async fn hit_vectors(&self, resp: &J) -> Vec<(String, vectors::VecType)> {
        let indices = hit_indices(resp);
        if indices.is_empty() {
            return Vec::new();
        }
        self.doc_vectors(&indices).await
    }

    /// Documents (search hits, `_mget` docs, one read by id, or a bare
    /// `_source`) without the vector fields their mapping has, on a server
    /// that leaves them out of `_source`: say how to ask for them, unless
    /// the request filters `_source` itself (`filtered`). `search`: in a
    /// search's body, else as a URL parameter.
    fn vectors_left_out(
        &self,
        docs: &[&J],
        vectors: &[(String, vectors::VecType)],
        filtered: bool,
        search: bool,
        out: &mut QueryOutcome,
    ) {
        if docs.is_empty() || vectors.is_empty() || filtered || !self.excludes_vectors() {
            return;
        }
        let has = |d: &J, n: &str| {
            d.get(n).is_some()
                || d.get("_source").and_then(|s| s.get(n)).is_some()
                || d.get("fields").and_then(|s| s.get(n)).is_some()
        };
        if docs.iter().any(|d| vectors.iter().any(|(n, _)| has(d, n))) {
            return;
        }
        let names = vectors
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        out.info(if search {
            format!(
                "Elasticsearch deja los vectores ({names}) fuera de _source: para verlos, agregá \"_source\": {{\"exclude_vectors\": false}} a la búsqueda."
            )
        } else {
            format!(
                "Elasticsearch deja los vectores ({names}) fuera de _source: para verlos, agregá ?_source_exclude_vectors=false a la petición."
            )
        });
    }

    /// The hits of a search response.
    fn hits(resp: &J) -> Vec<&J> {
        resp.at(&["hits", "hits"])
            .and_then(J::as_arr)
            .unwrap_or(&[])
            .iter()
            .collect()
    }

    /// A write's (or a k-NN search's) body with what the server needs that
    /// DBine writes another way: bit (binary) vectors given one 0 / 1 per
    /// dimension, as results and scripts show them, packed into their bytes
    /// from the target's mapping; and, on Elasticsearch 7, the
    /// `"index": false` of vectors without a vector index (it has no such
    /// parameter). `None`: as it is.
    async fn adapted_body(&self, req: &Request) -> Option<String> {
        let body = req.body.as_deref()?;
        if !matches!(req.method.as_str(), "PUT" | "POST") {
            return None;
        }
        let segs = req.segments();
        let index = segs.first().copied().filter(|s| !s.starts_with('_'));
        let op = segs.iter().copied().find(|s| s.starts_with('_'));
        if self.before_8() && body.contains("dense_vector") {
            return vectors::strip_unindexed(body);
        }
        // Only a body with arrays can hold a vector.
        if !body.contains('[') {
            return None;
        }
        let has_bits =
            |f: &[(String, vectors::VecType)]| f.iter().any(|(_, t)| t.elem == vectors::Elem::Bit);
        match op? {
            "_bulk" => {
                let indices = vectors::bulk_indices(body, index);
                if indices.is_empty() {
                    return None;
                }
                let fields: HashMap<String, Vec<(String, vectors::VecType)>> = indices
                    .iter()
                    .cloned()
                    .zip(self.index_vectors(&indices).await)
                    .filter(|(_, f)| has_bits(f))
                    .collect();
                if fields.is_empty() {
                    return None;
                }
                vectors::pack_bulk(body, index, &|i| fields.get(i).cloned())
            }
            // A k-NN search's query vector of a bit field, one 0 / 1 per
            // dimension (see `vector_search`).
            "_search" => {
                let fields = self.index_vectors(&[index?.to_string()]).await.pop()?;
                if !has_bits(&fields) {
                    return None;
                }
                let mut q = J::parse(body).ok()?;
                vector_search::pack_query_bits(&mut q, &fields).then(|| q.compact())
            }
            op @ ("_doc" | "_create" | "_update" | "_update_by_query") => {
                let fields = self.index_vectors(&[index?.to_string()]).await.pop()?;
                if !has_bits(&fields) {
                    return None;
                }
                let mut doc = J::parse(body).ok()?;
                let changed = if matches!(op, "_doc" | "_create") {
                    vectors::pack_bits(&mut doc, &fields)
                } else {
                    vectors::pack_partial(&mut doc, &fields)
                };
                changed.then(|| doc.compact())
            }
            _ => None,
        }
    }

    async fn run_request(
        &self,
        req: &Request,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        if self.read_only && !read_only_allows(req) {
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó {} {}. Solo se permiten GET, HEAD y POST a _search, _count, _msearch, _sql, _mget, _field_caps, _validate y _explain.",
                req.method,
                req.path_only()
            )));
        }
        if !read_only_allows(req) {
            // It may change a mapping.
            self.vector_fields
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        let segs = req.segments();
        if counts_only(max_rows, out) && segs == ["_sql"] {
            // The count on click of `POST _sql` with only a query: the
            // native count, as for bare SQL.
            let body = req.body.as_deref().and_then(|b| J::parse(b).ok());
            let only_query = body.as_ref().and_then(J::as_obj).is_some_and(|o| {
                o.iter()
                    .all(|(k, _)| matches!(k.as_str(), "query" | "fetch_size"))
            });
            let stmt = body
                .as_ref()
                .and_then(|b| b.get("query"))
                .and_then(J::as_str);
            if let (true, Some(stmt)) = (only_query, stmt) {
                if let Some(n) = self.sql_count(stmt).await {
                    out.begin_result(Vec::new());
                    if let Some(r) = out.results.last_mut() {
                        r.total_rows = n;
                    }
                    return Ok(());
                }
            }
        }
        let mut path = req.path.clone();
        let is_cat = segs.first() == Some(&"_cat");
        if is_cat && req.query_param("format").is_none() {
            path.push(if path.contains('?') { '&' } else { '?' });
            path.push_str("format=json");
        }
        let mut rb = self.request(&req.method, &path);
        let adapted = match self.knn_engines(req, out)? {
            Some(body) => Some(body),
            None => self.adapted_body(req).await,
        };
        if self.before_8() && matches!(req.method.as_str(), "PUT" | "POST") {
            let fields = vectors::indexed_vectors(req.body.as_deref().unwrap_or(""));
            if !fields.is_empty() {
                out.warning(format!(
                    "Elasticsearch 7 no tiene índices vectoriales (ANN): el de {} no tiene efecto; se busca con script_score.",
                    fields.join(", ")
                ));
            }
        }
        if let Some(body) = adapted.as_ref().or(req.body.as_ref()) {
            let ndjson = req.is_ndjson() || segs.iter().any(|s| matches!(*s, "_bulk" | "_msearch"));
            rb = if ndjson {
                let mut b = body.clone();
                b.push('\n');
                rb.header("Content-Type", "application/x-ndjson").body(b)
            } else {
                rb.header("Content-Type", "application/json")
                    .body(body.clone())
            };
        }
        let (status, text) = http::send(rb).await?;
        if req.method == "HEAD" {
            out.begin_result(vec![rcol("status", "")]);
            out.push_row(vec![status.into()], max_rows);
            return Ok(());
        }
        if status >= 400 {
            let msg = security::explain_error(req, es_error_message(status, &text));
            return Err(Error::Statement(Box::new(
                ScriptError::new(msg).with_code(es_error_code(status, &text)),
            )));
        }
        let Ok(resp) = J::parse(&text) else {
            flatten::push_text(out, &text, max_rows);
            return Ok(());
        };
        if segs.contains(&"_bulk") {
            if let Some(msg) = bulk_failure(&resp) {
                return Err(Error::Query(msg));
            }
        }
        let vectors = self.hit_vectors(&resp).await;
        if let Some(responses) = resp.get("responses").and_then(J::as_arr) {
            // `_msearch`: a header line, then each search's body.
            let bodies: Vec<Option<J>> = req
                .body
                .as_deref()
                .unwrap_or("")
                .lines()
                .filter(|l| !l.trim().is_empty())
                .skip(1)
                .step_by(2)
                .map(|l| J::parse(l).ok())
                .collect();
            for (i, r) in responses.iter().enumerate() {
                match r.get("error") {
                    Some(_) => out.warning(format!(
                        "Búsqueda {}: {}",
                        i + 1,
                        es_error_message(400, &r.compact())
                    )),
                    None => {
                        flatten::push_search_typed(out, r, max_rows, &vectors);
                        let body = bodies.get(i).and_then(Option::as_ref);
                        let filtered = source_filtered(body, &req.path);
                        self.vectors_left_out(&Self::hits(r), &vectors, filtered, true, out);
                    }
                }
            }
        } else if resp.at(&["hits", "hits"]).is_some() {
            flatten::push_search_typed(out, &resp, max_rows, &vectors);
            let body = req.body.as_deref().and_then(|b| J::parse(b).ok());
            let filtered = source_filtered(body.as_ref(), &req.path);
            self.vectors_left_out(&Self::hits(&resp), &vectors, filtered, true, out);
        } else if let Some((index, doc)) = single_doc(req, &resp) {
            let vectors = self.doc_vectors(&[index]).await;
            flatten::push_docs_typed(out, [doc], max_rows, &vectors);
            let filtered = source_filtered(None, &req.path);
            self.vectors_left_out(&[&resp], &vectors, filtered, false, out);
        } else if let (Some(docs), true) = (
            resp.get("docs").and_then(J::as_arr),
            segs.contains(&"_mget"),
        ) {
            flatten::push_docs_typed(out, docs.iter().map(flatten::hit_doc), max_rows, &vectors);
            let found: Vec<&J> = docs.iter().filter(|d| d.get("_source").is_some()).collect();
            let body = req.body.as_deref().and_then(|b| J::parse(b).ok());
            // `_mget` takes `_source` per document too.
            let per_doc = body
                .as_ref()
                .and_then(|b| b.get("docs"))
                .and_then(J::as_arr)
                .is_some_and(|d| d.iter().any(|x| x.get("_source").is_some()));
            let filtered = per_doc || source_filtered(body.as_ref(), &req.path);
            self.vectors_left_out(&found, &vectors, filtered, false, out);
        } else if resp.get("columns").is_some() || resp.get("schema").is_some() {
            self.push_sql(&resp, max_rows, out).await?;
        } else {
            flatten::push_generic(out, &resp, max_rows);
        }
        Ok(())
    }

    /// `_validate/query?explain&rewrite` of a search's query: the rewritten
    /// Lucene query, without running the search.
    async fn validate(&self, target: &str, body: Option<&J>, q: Option<&str>) -> Result<J> {
        let mut path = if target.is_empty() {
            "/_validate/query".to_string()
        } else {
            format!("/{target}/_validate/query")
        };
        path.push_str("?explain=true&rewrite=true");
        if let Some(q) = q {
            path.push_str("&q=");
            path.push_str(q);
        }
        let mut rb = self.request("POST", &path);
        if let Some(query) = body.and_then(|b| b.get("query")) {
            let b = J::Obj(vec![("query".into(), query.clone())]);
            rb = rb
                .header("Content-Type", "application/json")
                .body(b.compact());
        }
        let text = self.call(rb).await?;
        J::parse(&text).map_err(|e| Error::Query(format!("Respuesta inesperada de _validate: {e}")))
    }

    /// Run a search with `"profile": true`.
    async fn profile(&self, method: &str, path: &str, body: Option<&J>) -> Result<J> {
        let mut b = match body {
            Some(J::Obj(o)) => o.clone(),
            _ => Vec::new(),
        };
        b.retain(|(k, _)| k != "profile");
        b.push(("profile".into(), J::Bool(true)));
        let rb = self
            .request(method, path)
            .header("Content-Type", "application/json")
            .body(J::Obj(b).compact());
        let text = self.call(rb).await?;
        J::parse(&text).map_err(|e| Error::Query(format!("Respuesta inesperada de _search: {e}")))
    }

    /// Plan of a SQL statement. Elasticsearch: `_sql/translate` to Query
    /// DSL, planned as a search on the `FROM` index. OpenSearch: its
    /// `_explain` operator tree, with the pushed-down searches planned
    /// under the index scans.
    async fn explain_sql(
        &self,
        stmt: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let select = stmt
            .trim_start()
            .get(..6)
            .is_some_and(|w| w.eq_ignore_ascii_case("select"));
        if analyze {
            self.run_sql(stmt, max_rows, out).await?;
        }
        if !select {
            out.info(format!(
                "`{}`: solo las consultas SELECT tienen plan de ejecución.",
                plan::clip(stmt, 80)
            ));
            return Ok(());
        }
        let sql_body = serde_json::json!({ "query": stmt });
        if self.opensearch {
            let path = if self.opendistro {
                "/_opendistro/_sql/_explain"
            } else {
                "/_plugins/_sql/_explain"
            };
            let text = self
                .call(self.request("POST", path).json(&sql_body))
                .await?;
            let e = J::parse(&text)
                .map_err(|e| Error::Query(format!("Respuesta inesperada de _explain: {e}")))?;
            let mut scans = Vec::new();
            plan::os_sql_plan(stmt, &e, &mut |i, d| {
                scans.push((i.to_string(), d.clone()));
                None
            });
            let mut subs = Vec::new();
            for (index, dsl) in &scans {
                subs.push(
                    self.search_plan(
                        stmt,
                        index,
                        "POST",
                        &format!("/{index}/_search"),
                        Some(dsl),
                        analyze,
                    )
                    .await?
                    .0
                    .root,
                );
            }
            let mut it = subs.into_iter();
            let mut p = plan::os_sql_plan(stmt, &e, &mut |_, _| it.next());
            p.actual = analyze && !scans.is_empty();
            out.plans.push(p);
        } else {
            let text = self
                .call(self.request("POST", "/_sql/translate").json(&sql_body))
                .await?;
            let dsl = J::parse(&text).map_err(|e| {
                Error::Query(format!("Respuesta inesperada de _sql/translate: {e}"))
            })?;
            let search = match plan::sql_from(stmt) {
                Some(index) => Some(
                    self.search_plan(
                        stmt,
                        &index,
                        "POST",
                        &format!("/{index}/_search"),
                        Some(&dsl),
                        analyze,
                    )
                    .await?
                    .0,
                ),
                None => None,
            };
            out.plans.push(plan::sql_plan(stmt, &dsl, search));
        }
        Ok(())
    }

    /// The plan of a search: estimated (validate) or actual (profiled run,
    /// whose response comes back too).
    async fn search_plan(
        &self,
        statement: &str,
        target: &str,
        method: &str,
        path: &str,
        body: Option<&J>,
        analyze: bool,
    ) -> Result<(dbine_driver::Plan, Option<J>)> {
        if analyze {
            let resp = self.profile(method, path, body).await?;
            Ok((
                plan::profiled_search(statement, target, body, &resp),
                Some(resp),
            ))
        } else {
            let q = path
                .split_once('?')
                .and_then(|(_, qs)| qs.split('&').find_map(|kv| kv.strip_prefix("q=")));
            let v = self.validate(target, body, q).await?;
            Ok((plan::estimated_search(statement, target, body, &v), None))
        }
    }

    fn sql_path(&self) -> (&'static str, &'static str) {
        if self.opendistro {
            ("/_opendistro/_sql", "/_opendistro/_sql/close")
        } else if self.opensearch {
            ("/_plugins/_sql", "/_plugins/_sql/close")
        } else {
            ("/_sql?format=json", "/_sql/close")
        }
    }

    /// The count on click of a SQL read on Elasticsearch: the statement
    /// translated to its search (`_sql/translate`), whose query goes to the
    /// index's `_count`, capped by the statement's `LIMIT`. `None` when that
    /// doesn't say the number of rows (aggregations, `TOP`, an index that
    /// isn't a plain name or pattern, OpenSearch): the rows are counted
    /// page by page instead.
    async fn sql_count(&self, stmt: &str) -> Option<u64> {
        if self.opensearch || self.opendistro {
            return None;
        }
        let (index, limit) = sql_count_target(stmt)?;
        let body = serde_json::json!({ "query": stmt });
        let text = self
            .call(self.request("POST", "/_sql/translate").json(&body))
            .await
            .ok()?;
        let search = J::parse(&text).ok()?;
        if search.get("aggregations").is_some() || search.get("aggs").is_some() {
            return None;
        }
        let count = match search.get("query") {
            Some(q) => serde_json::json!({ "query": q }),
            None => serde_json::json!({}),
        };
        let text = self
            .call(
                self.request("POST", &format!("/{index}/_count"))
                    .json(&count),
            )
            .await
            .ok()?;
        let n = J::parse(&text).ok()?.get("count")?.as_u64()?;
        Some(limit.map_or(n, |l| n.min(l)))
    }

    async fn run_sql(&self, stmt: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        // OpenSearch's SQL deletes when the cluster allows it.
        if self.read_only && !sql_reads(stmt) {
            let kw = stmt
                .split_whitespace()
                .next()
                .unwrap_or("SQL")
                .to_uppercase();
            return Err(Error::Query(format!(
                "Conexión de solo lectura: se bloqueó una sentencia {kw}. Solo se permiten lecturas (SELECT, SHOW, EXPLAIN)."
            )));
        }
        if counts_only(max_rows, out) {
            if let Some(n) = self.sql_count(stmt).await {
                out.begin_result(Vec::new());
                if let Some(r) = out.results.last_mut() {
                    r.total_rows = n;
                }
                return Ok(());
            }
        }
        let (path, _) = self.sql_path();
        // The count on click (`max_rows` 0) the native way failed: it reads
        // whole pages, counting their rows.
        let fetch = if counts_only(max_rows, out) {
            1000
        } else {
            (max_rows + 1).clamp(1, 1000)
        };
        // OpenSearch wants a pattern after SHOW TABLES; Elasticsearch doesn't.
        let bare_show = stmt
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>()
            == ["show", "tables"];
        let stmt = if self.opensearch && bare_show {
            "SHOW TABLES LIKE %"
        } else {
            stmt
        };
        let mut body = serde_json::json!({ "query": stmt });
        // OpenSearch only pages SELECTs; its SHOW / DESCRIBE reject fetch_size.
        if !self.opensearch
            || stmt
                .trim_start()
                .get(..6)
                .is_some_and(|w| w.eq_ignore_ascii_case("select"))
        {
            body["fetch_size"] = fetch.into();
        }
        let (status, text) = http::send(self.request("POST", path).json(&body)).await?;
        if status >= 400 {
            let msg = es_error_message(status, &text);
            let mut se = ScriptError::new(msg.clone()).with_code(es_error_code(status, &text));
            if let Some((line, col)) = sql_position(&msg) {
                se = se
                    .at_line(line)
                    .at_offset(steps::offset_of(stmt, line, col));
            }
            return Err(Error::Statement(Box::new(se)));
        }
        let resp =
            J::parse(&text).map_err(|e| Error::Query(format!("Respuesta SQL inesperada: {e}")))?;
        self.push_sql(&resp, max_rows, out).await
    }

    /// A SQL response (Elasticsearch `columns`/`rows` or OpenSearch
    /// `schema`/`datarows`), following the cursor until past `max_rows`.
    async fn push_sql(&self, first: &J, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let cols = first
            .get("columns")
            .or_else(|| first.get("schema"))
            .and_then(J::as_arr)
            .unwrap_or(&[]);
        out.begin_result(
            cols.iter()
                .map(|c| {
                    let name = c
                        .get("alias")
                        .or_else(|| c.get("name"))
                        .map(J::text)
                        .unwrap_or_default();
                    rcol(&name, &c.get("type").map(J::text).unwrap_or_default())
                })
                .collect(),
        );
        let (path, close) = self.sql_path();
        let count = counts_only(max_rows, out);
        let mut page = first.clone();
        loop {
            let rows = page
                .get("rows")
                .or_else(|| page.get("datarows"))
                .and_then(J::as_arr)
                .unwrap_or(&[]);
            for r in rows {
                // Past the cap a row is only counted.
                if out.wants_row(max_rows) {
                    out.push_row(
                        r.as_arr().unwrap_or(&[]).iter().map(J::cell).collect(),
                        max_rows,
                    );
                } else {
                    out.count_row();
                }
            }
            let Some(cursor) = page
                .get("cursor")
                .and_then(J::as_str)
                .filter(|c| !c.is_empty())
                .map(str::to_string)
            else {
                break;
            };
            let cut = !count && out.results.last().is_some_and(|r| r.truncated);
            if cut {
                // The rest stays on the server: the total is only how far
                // it got ("5.000+"; counted on click).
                let sink = out.sink.is_some();
                if let Some(r) = out.results.last_mut() {
                    r.total_exact = false;
                    if !sink {
                        r.total_rows = r.rows.len() as u64;
                    }
                }
            }
            if cut || rows.is_empty() {
                // Free the server-side cursor; failing to is harmless.
                let _ = http::send(
                    self.request("POST", close)
                        .json(&serde_json::json!({ "cursor": cursor })),
                )
                .await;
                break;
            }
            let text = self
                .call(
                    self.request("POST", path)
                        .json(&serde_json::json!({ "cursor": cursor })),
                )
                .await?;
            page = J::parse(&text)
                .map_err(|e| Error::Query(format!("Respuesta SQL inesperada: {e}")))?;
        }
        Ok(())
    }
}

#[async_trait]
impl Session for EsSession {
    async fn script_changes(&mut self, text: &str) -> Result<Option<Vec<dbine_driver::Change>>> {
        Ok(changes(text))
    }
    fn tls_pin_seen(&self) -> Option<String> {
        self.tls_pin.clone()
    }
    async fn server_version(&mut self) -> Result<String> {
        Ok(self.version.clone())
    }

    async fn list_databases(&mut self) -> Result<Vec<String>> {
        Ok(vec!["default".into()])
    }

    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        stats::row_estimates(self).await
    }

    /// Indices, aliases and data streams have no comments.
    async fn object_comments(&mut self) -> Result<Vec<dbine_driver::stats::ObjectComment>> {
        Ok(Vec::new())
    }

    /// The listings of the kinds asked for, narrowed by the name (see
    /// `objects_page`).
    async fn list_objects_page(
        &mut self,
        q: &dbine_driver::ObjectQuery,
    ) -> Result<dbine_driver::ObjectPage> {
        self.objects_page(q).await
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let obj = |kind: &str, name: String| DbObject {
            kind: kind.into(),
            schema: None,
            name,
            parent: None,
        };
        let mut out = Vec::new();
        let indices = self
            .get_json("/_cat/indices?format=json&h=index&s=index")
            .await?;
        for i in indices.as_arr().unwrap_or(&[]) {
            if let Some(n) = i
                .get("index")
                .and_then(J::as_str)
                .filter(|n| self.visible(n))
            {
                out.push(obj(kinds::INDEX, n.to_string()));
            }
        }
        if let Ok(aliases) = self
            .get_json("/_cat/aliases?format=json&h=alias&s=alias")
            .await
        {
            let mut seen: Vec<&str> = Vec::new();
            for a in aliases.as_arr().unwrap_or(&[]) {
                if let Some(n) = a
                    .get("alias")
                    .and_then(J::as_str)
                    .filter(|n| self.visible(n) && !seen.contains(n))
                {
                    seen.push(n);
                    out.push(obj(KIND_ALIAS, n.to_string()));
                }
            }
        }
        // Data streams: absent on old clusters, may be forbidden; skip then.
        if let Ok(ds) = self.get_json("/_data_stream").await {
            let mut names: Vec<String> = ds
                .get("data_streams")
                .and_then(J::as_arr)
                .unwrap_or(&[])
                .iter()
                .filter_map(|d| d.get("name").and_then(J::as_str))
                .filter(|n| self.visible(n))
                .map(str::to_string)
                .collect();
            names.sort();
            out.extend(names.into_iter().map(|n| obj(kinds::STREAM, n)));
        }
        Ok(out)
    }

    async fn columns(&mut self, o: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let m = self.get_json(&format!("/{}/_mapping", o.name)).await?;
        let mut fields: Vec<(String, String)> = Vec::new();
        for (_, idx) in m.as_obj().into_iter().flatten() {
            for f in flatten::mapping_fields(idx.get("mappings").unwrap_or(&J::Null)) {
                if !fields.iter().any(|(n, _)| *n == f.0) {
                    fields.push(f);
                }
            }
        }
        Ok(fields
            .into_iter()
            .map(|(name, data_type)| ColumnInfo {
                name,
                data_type,
                nullable: true,
                primary_key: false,
                auto_increment: false,
                default_value: None,
            })
            .collect())
    }

    async fn definition(&mut self, o: &ObjectRef) -> Result<Option<String>> {
        let path = if o.kind == kinds::STREAM {
            format!("/_data_stream/{}", o.name)
        } else {
            format!("/{}", o.name)
        };
        Ok(Some(self.get_json(&path).await?.pretty()))
    }

    /// Every visible index with its mapping (dotted sub-fields), shards,
    /// replicas, refresh interval, aliases and `dynamic` as designer
    /// options, and its `_meta.description` as comment. Data streams'
    /// backing indices are hidden (they start with a dot).
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        let path = if self.show_system {
            "/_all?flat_settings=true&expand_wildcards=all"
        } else {
            "/_all?flat_settings=true"
        };
        let all = self.get_json(path).await?;
        let mut out: Vec<TableSchema> = all
            .as_obj()
            .into_iter()
            .flatten()
            .filter(|(name, _)| self.visible(name))
            .map(|(name, idx)| ddl::index_schema(name, idx, self.flavor()))
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// A `match_all` search; on Elasticsearch 9.2+ it asks for the vectors
    /// too (see [`EsSession::excludes_vectors`]).
    fn browse_query(&self, o: &ObjectRef, limit: u32) -> String {
        let source = if self.excludes_vectors() {
            "\n  \"_source\": { \"exclude_vectors\": false },"
        } else {
            ""
        };
        format!(
            "GET /{}/_search\n{{\n  \"size\": {limit},{source}\n  \"query\": {{ \"match_all\": {{}} }}\n}}",
            o.name
        )
    }

    /// One `_search` per index (see [`value_search`]); `None` for the
    /// whole database, which isn't a key-value search here.
    async fn search_values(
        &mut self,
        search: &dbine_driver::value_search::ValueSearch,
    ) -> Result<Option<dbine_driver::value_search::ValueSearchReport>> {
        let Some(table) = &search.table else {
            return Ok(None);
        };
        let case_param = self.case_insensitive_queries();
        let Some(text) = value_search::request_with(&table.name, search, case_param)? else {
            return Ok(Some(Default::default()));
        };
        let mut out = QueryOutcome::default();
        self.execute(&text, search.row_limit() as usize, &mut out)
            .await?;
        Ok(Some(value_search::report(search, &out)))
    }

    /// Requests and SQL statements one after another, as the Dev Tools
    /// console sends a selection: a failing one stops the script unless the
    /// editor run continues on errors, as the console does (see
    /// `Step::end`). A line that's neither runs nothing.
    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let cmds = console::parse_located(text).map_err(|e| {
            Error::from(
                ScriptError::new(e.message)
                    .at_offset(e.offset)
                    .at_line(e.line),
            )
        })?;
        if cmds.is_empty() {
            return Err(Error::Query(
                "No hay ninguna petición para ejecutar.".into(),
            ));
        }
        let own = out.current_statement.is_none();
        self.interrupted.store(false, Ordering::SeqCst);
        for (i, c) in cmds.iter().enumerate() {
            if self.interrupted.load(Ordering::SeqCst) {
                return Err(Error::Cancelled);
            }
            let step = Step::start(out, own, i, c.offset, c.line);
            let r = match &c.command {
                Command::Http(r) => self.run_request(r, max_rows, out).await,
                Command::Sql(s) => self.run_sql(s, max_rows, out).await,
            };
            let r = r.map_err(|e| {
                if self.interrupted.load(Ordering::SeqCst) {
                    Error::Cancelled
                } else {
                    e
                }
            });
            step.end(out, r)?;
        }
        Ok(())
    }

    /// `_search` requests and SQL `SELECT`s get plans (see [`plan`]); other
    /// requests have none: with `analyze` they run as in `execute`,
    /// without it they're skipped.
    async fn explain(
        &mut self,
        text: &str,
        analyze: bool,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let cmds = console::parse(text).map_err(Error::Query)?;
        if cmds.is_empty() {
            return Err(Error::Query(
                "No hay ninguna petición para ejecutar.".into(),
            ));
        }
        for c in &cmds {
            let r = match c {
                Command::Sql(s) => {
                    self.explain_sql(s, analyze, max_rows, out).await?;
                    continue;
                }
                Command::Http(r) => r,
            };
            let label = format!("{} {}", r.method, r.path);
            let segs = r.segments();
            let is_search =
                matches!(r.method.as_str(), "GET" | "POST") && segs.last() == Some(&"_search");
            if !is_search {
                out.info(format!("`{label}`: solo las búsquedas (_search) y las consultas SQL tienen plan de ejecución."));
                if analyze {
                    self.run_request(r, max_rows, out).await?;
                }
                continue;
            }
            let target = segs[..segs.len() - 1].join("/");
            let body = match r.body.as_deref() {
                Some(b) => Some(J::parse(b).map_err(|e| {
                    Error::Query(format!("El cuerpo de {label} no es JSON válido: {e}"))
                })?),
                None => None,
            };
            let statement = match &r.body {
                Some(b) => format!("{label}\n{b}"),
                None => label.clone(),
            };
            let (p, resp) = self
                .search_plan(
                    &statement,
                    &target,
                    &r.method,
                    &r.path,
                    body.as_ref(),
                    analyze,
                )
                .await?;
            if let Some(resp) = resp {
                let vectors = self.hit_vectors(&resp).await;
                flatten::push_search_typed(out, &resp, max_rows, &vectors);
            }
            out.plans.push(p);
        }
        Ok(())
    }

    /// Every snapshot of every registered repository, newest first.
    async fn backups(&mut self, _database: Option<&str>) -> Result<Vec<dbine_driver::BackupEntry>> {
        let parse = |body: String| {
            serde_json::from_str::<serde_json::Value>(&body)
                .map_err(|e| Error::Query(format!("Respuesta inesperada del servidor: {e}")))
        };
        let repos =
            backup::repositories(&parse(self.call(self.request("GET", "/_snapshot")).await?)?);
        let mut all = Vec::new();
        for (repo, ty) in repos {
            let path = format!("/_snapshot/{}/_all", ddl::path_segment(&repo));
            let body = parse(self.call(self.request("GET", &path)).await?)?;
            all.extend(backup::entries(&repo, &ty, &body));
        }
        all.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        Ok(all.into_iter().map(|(_, e)| e).collect())
    }

    async fn principals(&mut self) -> Result<Vec<dbine_driver::Principal>> {
        security::principals(self).await
    }

    async fn grants(&mut self, principal: &str) -> Result<Vec<dbine_driver::Grant>> {
        security::grants(self, principal).await
    }

    async fn privileges(&mut self) -> Result<Vec<dbine_driver::Privilege>> {
        security::privileges(self).await
    }

    async fn monitor(&mut self) -> Result<MonitorSnapshot> {
        let mut s = MonitorSnapshot::default();
        s.info.push(("Versión".into(), self.version.clone()));
        let mut refused = Vec::new();
        match self.get_json("/_cluster/health").await {
            Ok(h) => monitor::from_health(&mut s, &h),
            Err(e) => refused.push(format!("_cluster/health ({e})")),
        }
        // The processors each node may use: the process CPU time is a
        // share of all of them.
        let os_info = match self
            .get_json("/_nodes/os?filter_path=nodes.*.os.available_processors,nodes.*.os.allocated_processors")
            .await
        {
            Ok(i) => Some(i),
            Err(e) => {
                refused.push(format!("_nodes/os ({e})"));
                None
            }
        };
        match self
            .get_json("/_nodes/stats/os,process,jvm,indices,fs,transport,http,thread_pool")
            .await
        {
            Ok(st) => monitor::from_node_stats(&mut s, &st, os_info.as_ref()),
            Err(e) => refused.push(format!("_nodes/stats ({e})")),
        }
        match self.get_json("/_tasks?detailed=true").await {
            Ok(t) => s.tables.insert(0, monitor::tasks(&t)),
            Err(e) => refused.push(format!("_tasks ({e})")),
        }
        let cat = "/_cat/indices?format=json&bytes=b&h=index,health,status,pri,rep,docs.count,docs.deleted,store.size,pri.store.size";
        match self.get_json(cat).await {
            Ok(c) => monitor::indices(&mut s, &c, self.show_system),
            Err(e) => refused.push(format!("_cat/indices ({e})")),
        }
        match self.get_json("/_cluster/pending_tasks").await {
            Ok(p) => s.tables.push(monitor::pending(&p)),
            Err(e) => refused.push(format!("_cluster/pending_tasks ({e})")),
        }
        if !refused.is_empty() {
            s.notes.push(format!(
                "No se pudieron leer (hace falta el privilegio de cluster «monitor»): {}.",
                refused.join("; ")
            ));
        }
        s.notes.push("La red que se informa es la de transporte entre nodos; las conexiones HTTP no informan bytes.".into());
        if !s
            .metrics
            .iter()
            .any(|m| m.key == "disk_read" || m.key == "disk_write")
        {
            s.notes.push("El servidor no informa la E/S de disco (fs.io_stats solo existe en Linux con acceso a /proc/diskstats).".into());
        }
        Ok(s)
    }

    async fn processes(&mut self) -> Result<Vec<dbine_driver::ServerProcess>> {
        let rb = self
            .request("GET", processes::LIST_PATH)
            .timeout(processes::QUERY_LIMIT);
        let body = self.call(rb).await?;
        let tasks = J::parse(&body)
            .map_err(|e| Error::Query(format!("Respuesta inesperada del servidor: {e}")))?;
        Ok(processes::rows(&tasks, &self.opaque_id))
    }

    async fn top_statements(
        &mut self,
        opts: &dbine_driver::TopStatementsOptions,
    ) -> Result<dbine_driver::TopStatements> {
        top_statements::read(self, opts).await
    }

    /// Requests are tasks: cancelling one is `POST _tasks/<id>/_cancel`.
    async fn cancel_query(&mut self, id: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden cancelar tareas.".into(),
            ));
        }
        let id = id.trim();
        if !processes::valid_task_id(id) {
            return Err(Error::Query(format!(
                "«{id}» no es un id de tarea (nodo:número)"
            )));
        }
        let (status, body) = http::send(self.request("GET", &format!("/_tasks/{id}"))).await?;
        if status >= 400 && status != 404 {
            return Err(Error::Query(es_error_message(status, &body)));
        }
        processes::check_cancel(id, status, &body, &self.opaque_id)?;
        let body = self
            .call(self.request("POST", &format!("/_tasks/{id}/_cancel")))
            .await?;
        match processes::cancel_failure(&body) {
            Some(why) => Err(Error::Query(format!(
                "no se pudo cancelar la tarea {id}: {why}"
            ))),
            None => Ok(()),
        }
    }

    /// Cluster and node settings, plugins and version (see [`settings`]).
    async fn server_settings(
        &mut self,
        database: Option<&str>,
    ) -> Result<dbine_driver::ServerSettings> {
        settings::read(self, database).await
    }

    /// Transforms and watches (Elasticsearch), transforms and alerting
    /// monitors (OpenSearch, Open Distro); see [`jobs`].
    async fn jobs(&mut self) -> Result<dbine_driver::JobList> {
        self.jobs_list().await
    }

    async fn job_detail(&mut self, id: &str) -> Result<dbine_driver::JobDetail> {
        self.job_info(id).await
    }

    async fn job_runs(&mut self, id: &str, limit: u32) -> Result<Vec<dbine_driver::JobRun>> {
        self.job_history(id, limit).await
    }

    async fn run_job(&mut self, id: &str) -> Result<()> {
        self.job_start(id).await
    }

    async fn stop_job(&mut self, _id: &str) -> Result<()> {
        Err(Error::Unsupported(
            "el clúster no permite detener una ejecución en curso de sus jobs".into(),
        ))
    }

    async fn set_job_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        self.job_enable(id, enabled).await
    }

    async fn job_script(&mut self, id: &str) -> Result<String> {
        self.job_create_script(id).await
    }

    async fn scheduler_info(&mut self) -> Result<dbine_driver::SchedulerInfo> {
        scheduler::info(self).await
    }

    async fn scheduler_items(&mut self, kind: &str) -> Result<dbine_driver::SchedulerList> {
        scheduler::items(self, kind).await
    }

    async fn scheduler_form(
        &mut self,
        kind: &str,
        id: Option<&str>,
    ) -> Result<dbine_driver::ObjectForm> {
        scheduler::form(self, kind, id).await
    }

    async fn scheduler_script(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        scheduler::script(self, kind, id, values).await
    }

    async fn scheduler_save(
        &mut self,
        kind: &str,
        id: Option<&str>,
        values: &dbine_driver::FormValues,
    ) -> Result<Option<String>> {
        scheduler::save(self, kind, id, values).await
    }

    async fn scheduler_delete_script(&mut self, kind: &str, id: &str) -> Result<String> {
        scheduler::delete_script(self, kind, id).await
    }

    async fn scheduler_delete(&mut self, kind: &str, id: &str) -> Result<()> {
        scheduler::delete(self, kind, id).await
    }

    async fn scheduler_action_form(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
    ) -> Result<dbine_driver::ObjectForm> {
        scheduler::action_form(self, kind, id, action).await
    }

    async fn scheduler_action_script(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &dbine_driver::FormValues,
    ) -> Result<String> {
        scheduler::action_script(self, kind, id, action, values).await
    }

    async fn scheduler_action(
        &mut self,
        kind: &str,
        id: &str,
        action: &str,
        values: &dbine_driver::FormValues,
    ) -> Result<()> {
        scheduler::action(self, kind, id, action, values).await
    }

    async fn run_job_from(&mut self, id: &str, step: &str) -> Result<()> {
        scheduler::run_from(self, id, step).await
    }

    async fn clear_job_history(&mut self, id: &str) -> Result<()> {
        scheduler::clear_history(self, id).await
    }

    async fn scheduler_logs(&mut self) -> Result<Vec<dbine_driver::MonitorTable>> {
        scheduler::logs(self).await
    }

    async fn profiler_start(
        &mut self,
        opts: &dbine_driver::ProfilerOptions,
    ) -> Result<dbine_driver::ProfilerStarted> {
        let (sampler, started) = profiler::start(self, opts).await?;
        self.profiler = Some(sampler);
        Ok(started)
    }

    async fn profiler_poll(&mut self) -> Result<Vec<dbine_driver::ProfiledStatement>> {
        let mut sampler = self
            .profiler
            .take()
            .ok_or_else(|| Error::State("el profiler no está iniciado".into()))?;
        let r = profiler::poll(self, &mut sampler).await;
        self.profiler = Some(sampler);
        r
    }

    async fn profiler_stop(&mut self) -> Result<()> {
        self.profiler = None;
        Ok(())
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        self.transfer_read(spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        self.transfer_load(spec, columns, source, progress).await
    }

    fn interrupter(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let (client, base, id) = (
            self.client.clone(),
            self.base.clone(),
            self.opaque_id.clone(),
        );
        let interrupted = self.interrupted.clone();
        Some(Arc::new(move || {
            interrupted.store(true, Ordering::SeqCst);
            let (client, base, id) = (client.clone(), base.clone(), id.clone());
            // Called from any thread, maybe outside a runtime: use our own.
            std::thread::spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(cancel_tasks(&client, &base, &id));
            });
        }))
    }

    /// Cluster privileges (see `permissions`); a cluster has no databases.
    async fn permissions(&mut self, _database: Option<&str>) -> Result<dbine_driver::Permissions> {
        permissions::check(self).await
    }

    /// The functions of the console's SQL lines (see [`functions`]); the
    /// query DSL has none.
    async fn function_catalog(&mut self) -> Result<Vec<dbine_driver::FunctionInfo>> {
        Ok(functions::catalog(self).await)
    }
}

/// Cancel the running tasks that carry our `X-Opaque-Id`.
async fn cancel_tasks(client: &reqwest::Client, base: &str, opaque_id: &str) {
    let Ok((200, body)) = http::send(client.get(format!("{base}/_tasks?detailed=false"))).await
    else {
        return;
    };
    let Ok(tasks) = J::parse(&body) else { return };
    for (_, node) in tasks.get("nodes").and_then(J::as_obj).into_iter().flatten() {
        for (task_id, t) in node.get("tasks").and_then(J::as_obj).into_iter().flatten() {
            let ours = t.at(&["headers", "X-Opaque-Id"]).and_then(J::as_str) == Some(opaque_id);
            if ours && t.get("cancellable").and_then(J::as_bool).unwrap_or(true) {
                let r = http::send(client.post(format!("{base}/_tasks/{task_id}/_cancel"))).await;
                tracing::debug!(task_id, ok = r.is_ok(), "cancel search task");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The count on click goes to the index's `_count` only for a plain
    /// single-index read; its `LIMIT` caps the count.
    #[test]
    fn sql_counts_target_one_index() {
        let t = |s: &str| sql_count_target(s);
        assert_eq!(
            t("SELECT k FROM logs WHERE g = 3;"),
            Some(("logs".into(), None))
        );
        assert_eq!(
            t("select k from \"logs-*\" order by k limit 70"),
            Some(("logs-*".into(), Some(70)))
        );
        assert_eq!(
            t("SELECT k FROM logs WHERE k IN (SELECT 1 LIMIT 2)"),
            Some(("logs".into(), None))
        );
        assert_eq!(t("SELECT TOP 5 k FROM logs"), None);
        assert_eq!(t("SELECT k FROM \"my logs\""), None);
        assert_eq!(t("SELECT k FROM a, b"), None);
        assert_eq!(t("SELECT k FROM (SELECT k FROM a)"), None);
        assert_eq!(t("SHOW TABLES"), None);
    }

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    /// OpenSearch's SQL deletes when the cluster allows it: an SQL
    /// statement or a `_sql` request that isn't a read is a change, and a
    /// read-only connection refuses it.
    #[test]
    fn sql_that_deletes_is_a_change_and_read_only_refuses_it() {
        let s = "DELETE FROM idx WHERE x = 1\n\nPOST /_plugins/_sql\n{\"query\": \"DELETE FROM idx WHERE x = 1\"}\n\nPOST /_plugins/_sql\n{\"query\": \"SELECT * FROM idx\"}\n\nPOST /_sql?format=json\n{\"cursor\": \"abc\"}\n\nSELECT * FROM idx";
        assert_eq!(change_lines(changes(s)), [1, 3]);
        let post = |path: &str, body: &str| Request {
            method: "POST".into(),
            path: path.into(),
            body: Some(body.into()),
        };
        for (path, body, reads) in [
            (
                "/_plugins/_sql",
                r#"{"query": "DELETE FROM idx WHERE x = 1"}"#,
                false,
            ),
            (
                "/_opendistro/_sql",
                r#"{"query": " delete from idx"}"#,
                false,
            ),
            ("/_sql", r#"{"query": "SELECT * FROM idx"}"#, true),
            (
                "/_plugins/_sql",
                r#"{"query": "/* c */ show tables like %"}"#,
                true,
            ),
            ("/_sql", r#"{"cursor": "abc"}"#, true),
            ("/_sql", "not json", false),
        ] {
            assert_eq!(read_only_allows(&post(path, body)), reads, "{path} {body}");
        }
        assert!(sql_reads("SELECT 1") && sql_reads(" DESCRIBE t") && sql_reads("(SELECT 1)"));
        assert!(!sql_reads("DELETE FROM idx") && !sql_reads(""));
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let s = "GET /i/_search\n\nPOST /i/_count\n{}\n\nPOST /i/_doc\n{\"a\": 1}\n\nDELETE /i\n\nSELECT * FROM i";
        assert_eq!(change_lines(changes(s)), [6, 9]);
        assert_eq!(changes(s).unwrap()[1].keyword, "DELETE /i");
        assert_eq!(
            change_lines(changes("GET /i/_search\nPOST /i/_count\n{}")),
            Vec::<u32>::new()
        );
        assert!(changes("GE /i").is_none());
    }

    #[test]
    fn single_documents_by_id() {
        let get = |path: &str| req("GET", path);
        let resp = J::parse(
            r#"{"_index":"docs-1","_id":"7","_version":1,"found":true,"_source":{"t":"x","v":[1,2]}}"#,
        )
        .unwrap();
        let (index, doc) = single_doc(&get("/docs/_doc/7"), &resp).unwrap();
        assert_eq!(index, "docs-1");
        assert_eq!(
            doc.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            ["_index", "_id", "t", "v"]
        );
        let missing = J::parse(r#"{"_index":"docs","_id":"8","found":false}"#).unwrap();
        assert!(single_doc(&get("/docs/_doc/8"), &missing).is_none());
        let src = J::parse(r#"{"t":"x","v":[1,2]}"#).unwrap();
        let (index, doc) = single_doc(&get("/docs/_source/7"), &src).unwrap();
        assert_eq!((index.as_str(), doc.len()), ("docs", 2));
        assert!(single_doc(&get("/docs/_search"), &src).is_none());
    }

    #[test]
    fn a_search_that_filters_its_source_gets_no_vector_hint() {
        let b = |s: &str| J::parse(s).unwrap();
        assert!(!source_filtered(None, "/x/_search"));
        assert!(!source_filtered(Some(&b(r#"{"query":{}}"#)), "/x/_search"));
        assert!(!source_filtered(
            Some(&b(r#"{"_source":true}"#)),
            "/x/_search"
        ));
        for f in [
            r#"{"_source":false}"#,
            r#"{"_source":["title"]}"#,
            r#"{"_source":"title"}"#,
            r#"{"_source":{"includes":["title"]}}"#,
        ] {
            assert!(source_filtered(Some(&b(f)), "/x/_search"), "{f}");
        }
        assert!(source_filtered(None, "/x/_search?_source_includes=title"));
        assert!(source_filtered(None, "/x/_search?q=a&_source=false"));
    }

    #[test]
    fn mappings_mark_each_index_and_aliases() {
        let m = J::parse(
            r#"{"a":{"mappings":{"properties":{"v":{"type":"dense_vector","dims":3}}}},"b":{"mappings":{"properties":{"w":{"type":"knn_vector","dimension":2}}}}}"#,
        )
        .unwrap();
        let got = mapping_fields_of(&m, &["a".into(), "b".into()]);
        let names = |n: &str| -> Vec<String> {
            got.iter()
                .find(|(i, _)| i == n)
                .map(|(_, f)| f.iter().map(|(x, _)| x.clone()).collect())
                .unwrap()
        };
        assert_eq!(
            (names("a"), names("b")),
            (vec!["v".to_string()], vec!["w".to_string()])
        );
        // An alias asked alone: the fields of every index it reaches.
        let got = mapping_fields_of(&m, &["alias".into()]);
        assert_eq!(got.iter().find(|(i, _)| i == "alias").unwrap().1.len(), 2);
        // Asked with others, a name the reply lacks gets nothing.
        let got = mapping_fields_of(&m, &["a".into(), "gone".into()]);
        assert!(got.iter().find(|(i, _)| i == "gone").unwrap().1.is_empty());
    }

    /// Every flavor cuts a console script into its requests, where
    /// `execute` numbers them.
    #[test]
    fn split_script_gives_one_unit_per_request() {
        for d in drivers() {
            for s in [
                "GET /_cat/indices\nGET /idx/_search\n{\n  \"query\": {\"match_all\": {}}\n}",
                "# c\nGET _cluster/health\n\nPOST idx/_count\n{\"query\": {\"term\": {\"a\": \"x;y\"}}}",
                "GET /_cat/indices\r\nGET /idx/_search\r\n{\"size\": 1}\r\n",
                "SELECT a FROM t;\nSELECT b FROM t;",
            ] {
                let units = d.split_script(s);
                let at: Vec<_> = units.iter().map(|u| (u.start, u.line)).collect();
                let numbered: Vec<_> = console::parse_located(s)
                    .unwrap()
                    .iter()
                    .map(|l| (l.offset, l.line))
                    .collect();
                assert_eq!(units.len(), 2, "{}: {s:?} {units:?}", d.info().id);
                assert_eq!(at, numbered);
            }
        }
    }

    fn session(version: &str, opensearch: bool) -> EsSession {
        EsSession {
            tls_pin: None,
            client: reqwest::Client::new(),
            base: "http://localhost:9200".into(),
            read_only: false,
            show_system: false,
            opensearch,
            opendistro: false,
            version: version.into(),
            opaque_id: "t".into(),
            profiler: None,
            interrupted: Arc::default(),
            vector_fields: Default::default(),
        }
    }

    /// Documents without the vectors their mapping has, on 9.2+: how to
    /// ask for them, in the body of a search or as a URL parameter.
    #[test]
    fn documents_without_their_vectors_say_how_to_ask() {
        let v = vec![(
            "emb".to_string(),
            vectors::VecType::new("dense_vector", Some(3), vectors::Elem::Float),
        )];
        let doc = J::parse(r#"{"_index":"i","_id":"1","_source":{"t":"x"}}"#).unwrap();
        let with = J::parse(r#"{"_index":"i","_id":"1","_source":{"emb":[1,2,3]}}"#).unwrap();
        let bare = J::parse(r#"{"t":"x"}"#).unwrap();
        let hint = |s: &EsSession, docs: &[&J], filtered: bool, search: bool| {
            let mut out = QueryOutcome::default();
            s.vectors_left_out(docs, &v, filtered, search, &mut out);
            out.messages
        };
        let es92 = session("Elasticsearch 9.2.0", false);
        assert!(hint(&es92, &[&doc], false, true)[0].contains("\"exclude_vectors\": false"));
        assert!(hint(&es92, &[&bare], false, false)[0].contains("?_source_exclude_vectors=false"));
        // Shown, filtered by the request, no documents, an older server: no hint.
        assert!(hint(&es92, &[&doc, &with], false, true).is_empty());
        assert!(hint(&es92, &[&doc], true, false).is_empty());
        assert!(hint(&es92, &[], false, true).is_empty());
        assert!(hint(&session("Elasticsearch 9.1.0", false), &[&doc], false, true).is_empty());
        assert!(hint(&session("OpenSearch 3.0.0", true), &[&doc], false, true).is_empty());
    }

    /// Elasticsearch 9.2+ leaves vectors out of `_source`: the browse asks
    /// for them, and only there (older servers refuse the option).
    #[test]
    fn the_browse_asks_for_vectors_where_they_are_left_out() {
        let o = ObjectRef {
            kind: kinds::INDEX.into(),
            schema: None,
            name: "docs".into(),
        };
        let asks = |v: &str, os: bool| {
            session(v, os)
                .browse_query(&o, 10)
                .contains("exclude_vectors")
        };
        assert!(asks("Elasticsearch 9.2.0", false));
        assert!(asks("Elasticsearch 10.0.1", false));
        assert!(!asks("Elasticsearch 9.1.5", false));
        assert!(!asks("Elasticsearch 8.15.3", false));
        assert!(!asks("OpenSearch 3.2.0", true));
        assert!(!asks("Elasticsearch", false));
        let q = session("Elasticsearch 9.2.0", false).browse_query(&o, 10);
        let (head, body) = q.split_once('\n').unwrap();
        assert_eq!(head, "GET /docs/_search");
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            body["_source"],
            serde_json::json!({"exclude_vectors": false})
        );
        // The grid's filters and sorts keep it.
        let sorted = ddl::sorted_browse(
            &q,
            &[dbine_driver::SortKey {
                column: "n".into(),
                descending: false,
            }],
            false,
        )
        .unwrap();
        assert!(sorted.contains("exclude_vectors"));
    }

    #[test]
    fn hits_name_their_indices() {
        let r = J::parse(r#"{"responses":[{"hits":{"hits":[{"_index":"a"},{"_index":"b"},{"_index":"a"}]}}],"docs":[{"_index":"c"}]}"#).unwrap();
        assert_eq!(hit_indices(&r), ["c", "a", "b"]);
    }

    #[test]
    fn sql_error_positions() {
        let m = "verification_exception: Found 1 problem\nline 2:8: Unknown column [nope]";
        assert_eq!(sql_position(m), Some((2, 8)));
        assert_eq!(
            sql_position("parsing_exception: line 1:15: mismatched input"),
            Some((1, 15))
        );
        assert_eq!(sql_position("no position here"), None);
        assert_eq!(steps::offset_of("SELECT a\nFROM t WHERE", 2, 6), 14);
    }

    #[test]
    fn error_codes() {
        assert_eq!(
            es_error_code(
                404,
                r#"{"error":{"type":"index_not_found_exception","reason":"x"},"status":404}"#
            ),
            "index_not_found_exception"
        );
        assert_eq!(es_error_code(502, "Bad gateway"), "HTTP 502");
    }

    fn req(method: &str, path: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            body: None,
        }
    }

    /// OpenSearch's default k-NN engine by version: Lucene for cosine on
    /// 2.18 alone (Faiss has it from 2.19), and NMSLIB refused for a new
    /// index from 3.0.
    #[test]
    fn opensearch_vector_engines_by_version() {
        let cosine = r#"{"settings":{"index":{"knn":true}},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","space_type":"cosinesimil"}}}}}"#;
        let l1 = r#"{"settings":{"index":{"knn":true}},"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","space_type":"l1","engine":"nmslib"}}}}}"#;
        let with = |method: &str, path: &str, body: &str| Request {
            method: method.into(),
            path: path.into(),
            body: Some(body.into()),
        };
        let run = |version: &str, opensearch: bool, r: &Request| {
            let mut out = QueryOutcome::default();
            let s = session(version, opensearch);
            let res = s.knn_engines(r, &mut out);
            (res, out.messages)
        };
        let lucene = |body: &str| {
            J::parse(body)
                .unwrap()
                .at(&["mappings", "properties", "v", "method", "engine"])
                .map(J::text)
        };
        // 2.18: the index's creation, a template and a mapping get Lucene.
        for path in ["/items", "/_index_template/t", "/items/_mapping"] {
            let body = if path.ends_with("_mapping") {
                r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","space_type":"cosinesimil"}}}}"#
            } else {
                cosine
            };
            let (res, msgs) = run("OpenSearch 2.18.0", true, &with("PUT", path, body));
            let out = res.unwrap().unwrap_or_else(|| panic!("{path}"));
            let engine = J::parse(&out)
                .unwrap()
                .at(&if path.ends_with("_mapping") {
                    vec!["properties", "v", "method", "engine"]
                } else {
                    vec!["mappings", "properties", "v", "method", "engine"]
                })
                .map(J::text);
            assert_eq!(engine.as_deref(), Some("lucene"), "{path}");
            assert!(
                msgs.iter()
                    .any(|m| m.contains("Lucene") && m.ends_with("Campos: v.")),
                "{msgs:?}"
            );
        }
        let (res, _) = run("OpenSearch 2.18.0", true, &with("PUT", "/items", cosine));
        assert_eq!(lucene(&res.unwrap().unwrap()).as_deref(), Some("lucene"));
        // Other versions, Elasticsearch, documents and reads: as written.
        for (v, os) in [
            ("OpenSearch 2.17.1", true),
            ("OpenSearch 2.19.0", true),
            ("OpenSearch 3.1.0", true),
            ("Elasticsearch 8.15.3", false),
            ("OpenSearch", true),
        ] {
            let (res, msgs) = run(v, os, &with("PUT", "/items", cosine));
            assert_eq!(res.unwrap(), None, "{v}");
            assert!(msgs.is_empty(), "{v}");
        }
        for r in [
            with("POST", "/items/_doc", cosine),
            with("GET", "/items", cosine),
            with("POST", "/items/_search", cosine),
        ] {
            assert_eq!(run("OpenSearch 2.18.0", true, &r).0.unwrap(), None);
        }
        // 3.x: a new index naming NMSLIB is refused, saying what to choose.
        let err = run("OpenSearch 3.1.0", true, &with("PUT", "/items", l1))
            .0
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("NMSLIB") && err.contains("Faiss o Lucene"),
            "{err}"
        );
        // Not before 3.0, and not on a mapping (an index made before 3.0
        // still takes it).
        assert_eq!(
            run("OpenSearch 2.19.0", true, &with("PUT", "/items", l1))
                .0
                .unwrap(),
            None
        );
        let mapping = r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","space_type":"l1","engine":"nmslib"}}}}"#;
        assert_eq!(
            run(
                "OpenSearch 3.1.0",
                true,
                &with("PUT", "/items/_mapping", mapping)
            )
            .0
            .unwrap(),
            None
        );
    }

    #[test]
    fn read_only_whitelist() {
        assert!(read_only_allows(&req("GET", "/idx/_doc/1")));
        assert!(read_only_allows(&req("POST", "/idx/_search?size=1")));
        assert!(read_only_allows(&req("POST", "/_sql?format=json")));
        assert!(read_only_allows(&req("POST", "/_plugins/_sql")));
        assert!(read_only_allows(&req("POST", "/_search/scroll")));
        assert!(!read_only_allows(&req("POST", "/idx/_doc")));
        assert!(!read_only_allows(&req("POST", "/idx/_doc/_search")));
        assert!(!read_only_allows(&req("POST", "/_bulk")));
        assert!(!read_only_allows(&req("PUT", "/idx")));
        assert!(!read_only_allows(&req("DELETE", "/idx")));
        assert!(!read_only_allows(&req("POST", "/idx/_delete_by_query")));
        assert!(!read_only_allows(&req("POST", "/idx")));
    }

    #[test]
    fn errors_are_one_line() {
        let body = r#"{"error":{"root_cause":[],"type":"index_not_found_exception","reason":"no such index [x]"},"status":404}"#;
        assert_eq!(
            es_error_message(404, body),
            "index_not_found_exception: no such index [x]"
        );
        let body = r#"{"error":{"type":"parsing_exception","reason":"bad","caused_by":{"reason":"deeper"}}}"#;
        assert_eq!(
            es_error_message(400, body),
            "parsing_exception: bad (causa: deeper)"
        );
        assert_eq!(
            es_error_message(502, "Bad gateway"),
            "HTTP 502: Bad gateway"
        );
    }

    #[test]
    fn bulk_failures_are_errors() {
        let ok = J::parse(r#"{"errors":false,"items":[{"index":{"status":201}}]}"#).unwrap();
        assert_eq!(bulk_failure(&ok), None);
        let bad = J::parse(
            r#"{"errors":true,"items":[{"index":{"status":201}},{"index":{"status":400,"error":{"type":"mapper_parsing_exception","reason":"bad year"}}}]}"#,
        )
        .unwrap();
        assert_eq!(
            bulk_failure(&bad).unwrap(),
            "_bulk: fallaron 1 de 2 operaciones. Primera: mapper_parsing_exception: bad year"
        );
    }

    #[test]
    fn cloud_id_decodes() {
        let enc = base64::engine::general_purpose::STANDARD
            .encode("us-east-1.aws.found.io:443$abc123$kib456");
        assert_eq!(
            cloud_id_url(&format!("my-dep:{enc}")).as_deref(),
            Some("https://abc123.us-east-1.aws.found.io:443")
        );
        let enc = base64::engine::general_purpose::STANDARD.encode("eu.example.io$es1$kb1");
        assert_eq!(
            cloud_id_url(&format!("x:{enc}")).as_deref(),
            Some("https://es1.eu.example.io")
        );
        assert_eq!(cloud_id_url("garbage"), None);
    }

    #[test]
    fn open_distro_variant() {
        let ids: Vec<&str> = drivers().iter().map(|d| d.info().id).collect();
        assert_eq!(ids, ["elasticsearch", "opensearch", "opendistro"]);
        let d = drivers()
            .into_iter()
            .find(|d| d.info().id == "opendistro")
            .unwrap();
        assert!(d.capabilities().monitor);
        assert!(!d.info().object_kinds.iter().any(|k| k.id == kinds::STREAM));
        let t = d.create_templates();
        assert!(t
            .iter()
            .all(|t| !t.template.contains("/_plugins/") && t.kind != kinds::STREAM));
        assert!(t.iter().any(|t| t.template.contains("/_opendistro/_ism/")));
        assert!(!d.designer().unwrap().data_types.contains(&"flat_object"));
    }

    #[test]
    fn elastic_cloud_uses_https_443() {
        let mut cfg = ConnectionConfig {
            host: "mi-deploy.es.eastus.azure.elastic-cloud.com".into(),
            port: 9200,
            ..Default::default()
        };
        assert_eq!(
            elastic_cloud_url(&cfg).as_deref(),
            Some("https://mi-deploy.es.eastus.azure.elastic-cloud.com:443")
        );
        cfg.host = "https://x.us-east-1.aws.found.io/".into();
        cfg.port = 0;
        assert_eq!(
            elastic_cloud_url(&cfg).as_deref(),
            Some("https://x.us-east-1.aws.found.io:443")
        );
        // A port of its own, another port, or not the cloud: left alone.
        cfg.host = "https://x.cloud.es.io:9243".into();
        assert_eq!(elastic_cloud_url(&cfg), None);
        cfg.host = "x.cloud.es.io".into();
        cfg.port = 9243;
        assert_eq!(elastic_cloud_url(&cfg), None);
        cfg.host = "es.local".into();
        cfg.port = 9200;
        assert_eq!(elastic_cloud_url(&cfg), None);
    }
}

#[cfg(test)]
mod tls_options_tests {
    use super::*;

    fn legacy(encrypt: bool, trust: bool) -> ConnectionConfig {
        ConnectionConfig {
            host: "db.example.com".into(),
            encrypt,
            trust_server_certificate: trust,
            ..Default::default()
        }
    }

    /// What the form saves for a new connection: every field's default.
    fn new_connection() -> ConnectionConfig {
        let mut c = legacy(false, false);
        for f in tls_fields() {
            if !f.default.is_empty() {
                c.options.insert(f.key.into(), f.default.into());
            }
        }
        c
    }

    fn level(c: &ConnectionConfig) -> TlsLevel {
        http::tls_for(c, &tls_fields()).unwrap().level
    }

    #[test]
    fn saved_connections_keep_their_tls_and_new_ones_verify() {
        // Today: ff and ft plain http, tf https verified, tt https without
        // verifying.
        assert_eq!(level(&legacy(false, false)), TlsLevel::Off);
        assert_eq!(level(&legacy(false, true)), TlsLevel::Off);
        assert_eq!(level(&legacy(true, false)), TlsLevel::VerifyFull);
        assert_eq!(level(&legacy(true, true)), TlsLevel::Unverified);
        // A new connection: TLS, verified.
        assert_eq!(level(&new_connection()), TlsLevel::VerifyFull);
        // Each one can be turned off.
        let mut plain = new_connection();
        plain.options.insert("protocol".into(), "http".into());
        assert_eq!(level(&plain), TlsLevel::Off);
        let mut skip = new_connection();
        skip.options
            .insert("verification_mode".into(), "none".into());
        assert_eq!(level(&skip), TlsLevel::Unverified);
        // No legacy field is left in the form.
        assert!(!tls_fields().iter().any(Field::is_legacy_tls));
    }

    #[test]
    fn an_https_url_in_the_host_keeps_trust_from_saved_connections() {
        // Today `trust` skips verification for an https URL typed in the
        // host even with `encrypt` off.
        let mut c = legacy(false, true);
        c.host = "https://db.example.com:443".into();
        assert_eq!(level(&c), TlsLevel::Unverified);
        c.trust_server_certificate = false;
        assert_eq!(level(&c), TlsLevel::VerifyFull);
        let mut n = new_connection();
        n.host = "http://db.example.com".into();
        assert_eq!(level(&n), TlsLevel::Off);
    }
}
