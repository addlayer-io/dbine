//! A notebook exported as a Python (Jupyter) notebook: a new `.ipynb` with
//! kernel `python3` that reproduces it (docs/notebooks.md › Export as a
//! Python notebook).
//!
//! - A setup cell opens one client per connection and database the cells
//!   use: a SQLAlchemy engine where the engine has a dialect, else the
//!   engine's own Python client (pymongo, redis, cassandra-driver…).
//! - Each SQL cell reads its result into a pandas DataFrame named after the
//!   cell; each DataFrame SQL cell runs `duckdb.sql(…).df()` over those
//!   DataFrames (DuckDB's replacement scans of pandas variables).
//! - Engines whose cells can't be mapped reasonably get a commented cell
//!   saying why, with the original text: every engine gets either a working
//!   cell or an explicit commented one.
//!
//! Secrets never go out. A connection reaches this module only as a
//! [`PyConn`], built from the non-secret fields (host, port, database,
//! user, a few named options): passwords, tokens, keys, connection strings,
//! secret-manager references and the SSH tunnel's credentials are never
//! copied into it. The generated code reads each secret from an environment
//! variable named after the connection (`DBINE_VENTAS_PG_PASSWORD`).

use super::{
    local, preview, result_outputs, CellKind, Notebook, NotebookCell, NotebookTarget, PreviewLimits,
};
use crate::connstring::{libpq_sslmode, Tls};
use dbine_driver::{ConnectionConfig, DriverInfo};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

// ---------------------------------------------------------------------------
// The connections, without secrets.

/// The options a [`PyConn`] may carry: names of things, never credentials.
const KEPT_OPTIONS: &[&str] = &[
    "account",
    "adb_service",
    "api_version",
    "auth_header",
    "auth_source",
    "aws_profile",
    "aws_region",
    "catalog",
    "cloud_id",
    // HelixDB Cloud's database behind a shared gateway (not a secret).
    "database_id",
    "cluster",
    "connect_by",
    "connect_descriptor",
    "datacenter",
    "dsn",
    "endpoint_url",
    "host_override",
    // Weaviate's gRPC API, for the SEARCH and AGGREGATE cells.
    "grpc_host",
    "grpc_port",
    "http_path",
    "iam",
    "informix_server",
    "instance",
    "location",
    "odbc_driver",
    "org",
    "output_location",
    "private_endpoints",
    "profile",
    "project_id",
    "region",
    "replica_set",
    "role",
    "schema",
    "service",
    "tenant",
    "wallet_dir",
    "warehouse",
    "workgroup",
    "workspace",
];

/// An SSH tunnel DBine opens for a connection: where it goes (no credentials).
#[derive(Debug, Clone, PartialEq)]
pub struct Tunnel {
    pub host: String,
    pub user: String,
    pub port: u16,
}

/// What the export knows of a connection: its non-secret fields only.
#[derive(Debug, Clone, PartialEq)]
pub struct PyConn {
    /// Tells connections apart (connection id and database); never written.
    pub key: String,
    /// The connection's name in DBine.
    pub name: String,
    pub driver: String,
    /// The driver's SQL dialect ("postgres", "mysql"…), "" if unknown.
    pub dialect: String,
    pub default_port: u16,
    /// Without credentials or query string, when it is a URL.
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username: String,
    /// TLS required: the saved bool, or the engine's own TLS options when
    /// the driver has them ([`Tls`]).
    pub encrypt: bool,
    pub tls: Tls,
    /// Only [`KEPT_OPTIONS`], and none that look like a credential.
    pub options: HashMap<String, String>,
    /// The sign-in method (`auth` / `auth_mode`): "aws_iam", "keypair"…
    pub auth: Option<String>,
    pub tunnel: Option<Tunnel>,
    /// The fields DBine reads from a secret manager (their keys only).
    pub secret_fields: Vec<String>,
    /// The driver has extra ODBC attributes set (not copied: they may hold credentials).
    pub odbc_extra: bool,
}

/// Something that looks like a credential in a value we'd otherwise keep.
fn looks_secret(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    [
        "password",
        "pwd=",
        "passwd",
        "token",
        "secret",
        "apikey",
        "api_key",
        "api-key",
        "accountkey",
        "sharedaccess",
        "sig=",
    ]
    .iter()
    .any(|k| l.contains(k))
}

/// A URL without its user info, query string and fragment; anything else as it is.
pub fn strip_url_credentials(host: &str) -> String {
    let h = host.trim();
    let Some(scheme_end) = h.find("://") else {
        return h.to_string();
    };
    let (scheme, rest) = h.split_at(scheme_end + 3);
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let authority = authority
        .rsplit_once('@')
        .map(|(_, a)| a)
        .unwrap_or(authority);
    format!("{scheme}{authority}{path}")
}

impl PyConn {
    /// The export's view of a saved connection on `database`. Secrets in
    /// `cfg` (the password, secret options, tunnel credentials, the
    /// secret-manager definitions) are not copied, whether or not they're
    /// present.
    pub fn new(
        key: &str,
        name: &str,
        cfg: &ConnectionConfig,
        info: Option<&DriverInfo>,
        database: &str,
    ) -> PyConn {
        let secret_keys: HashSet<&str> = info
            .map(|i| {
                i.fields
                    .iter()
                    .filter(|f| f.secret)
                    .map(|f| f.key)
                    .collect()
            })
            .unwrap_or_default();
        let options = KEPT_OPTIONS
            .iter()
            .filter(|k| !secret_keys.contains(**k))
            .filter_map(|k| {
                cfg.option(k).map(|v| {
                    (
                        k.to_string(),
                        if v.contains("://") {
                            strip_url_credentials(v)
                        } else {
                            v.trim().to_string()
                        },
                    )
                })
            })
            .filter(|(_, v)| !v.is_empty() && !looks_secret(v))
            .collect();
        let tunnel = (cfg.option("ssh.enabled") == Some("true")).then(|| Tunnel {
            host: cfg.option("ssh.host").unwrap_or("").to_string(),
            user: cfg.option("ssh.user").unwrap_or("").to_string(),
            port: cfg
                .option("ssh.port")
                .and_then(|p| p.parse().ok())
                .unwrap_or(22),
        });
        // Only which fields: the definitions (where each secret is) stay out.
        let secret_fields = match cfg.option(dbine_core::secret_sources::OPTION) {
            None => Vec::new(),
            Some(json) => match serde_json::from_str::<Map<String, Value>>(json) {
                Ok(m) => m
                    .keys()
                    .filter(|k| {
                        k.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                    })
                    .cloned()
                    .collect(),
                Err(_) => vec!["password".into()],
            },
        };
        let host = strip_url_credentials(&cfg.host);
        let tls = Tls::of(cfg, info);
        let username = cfg.username_or_empty().trim().to_string();
        let database = if database.is_empty() {
            cfg.database.clone()
        } else {
            database.to_string()
        };
        PyConn {
            key: key.to_string(),
            name: name.to_string(),
            driver: cfg.driver.clone(),
            dialect: info.map(|i| i.dialect.to_string()).unwrap_or_default(),
            default_port: info.map(|i| i.default_port).unwrap_or(0),
            host,
            port: cfg.port,
            database: if looks_secret(&database) {
                String::new()
            } else {
                database
            },
            username: if looks_secret(&username) {
                String::new()
            } else {
                username
            },
            encrypt: tls.encrypt,
            tls,
            options,
            auth: cfg
                .option("auth")
                .or(cfg.option("auth_mode"))
                .filter(|a| {
                    a.len() <= 40
                        && a.chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                })
                .map(str::to_string),
            tunnel,
            secret_fields,
            odbc_extra: cfg.option("extra").is_some()
                && info.is_some_and(|i| i.fields.iter().any(|f| f.key == "extra")),
        }
    }

    fn opt(&self, k: &str) -> Option<&str> {
        self.options
            .get(k)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }

    fn port(&self) -> u16 {
        if self.port == 0 {
            self.default_port
        } else {
            self.port
        }
    }

    fn is_odbc(&self) -> bool {
        ODBC_IDS.contains(&self.driver.as_str())
    }
}

/// The drivers that connect through ODBC (crates/drivers/odbc).
pub(crate) const ODBC_IDS: &[&str] = &[
    "access",
    "altibase",
    "cache",
    "cloudera",
    "cubrid",
    "dameng",
    "db2",
    "db2i",
    "db2zos",
    "dbase",
    "exasol",
    "gbase8s",
    "heavydb",
    "hive",
    "ignite",
    "ignite3",
    "impala",
    "informix",
    "ingres",
    "iris",
    "kyuubi",
    "machbase",
    "maxdb",
    "mimer",
    "monetdb",
    "netezza",
    "netsuite",
    "nuodb",
    "ocient",
    "odbc",
    "openedge",
    "spark",
    "sqlanywhere",
    "sqream",
    "sybase",
    "teradata",
    "vertica",
    "virtuoso",
    "zen",
];

// ---------------------------------------------------------------------------
// Python text.

/// A Python string literal on one line ("…").
pub fn py_lit(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The text of a [`py_lit`] literal; `None` for any other expression.
pub fn py_unlit(lit: &str) -> Option<String> {
    let inner = lit.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            return None;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'x' => {
                let hex: String = chars.by_ref().take(2).collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A Python triple-quoted string with `s` exactly (SQL, a script).
pub fn py_block(s: &str) -> String {
    let s = s.replace("\r\n", "\n");
    let s = s.trim_matches('\n');
    let mut out = String::from("\"\"\"");
    let mut quotes = 0;
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => {
                quotes += 1;
                // Every third quote in a row, and a quote right before the end, escaped.
                if quotes % 3 == 0 || i + 1 == chars.len() {
                    out.push_str("\\\"");
                } else {
                    out.push('"');
                }
                continue;
            }
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
        quotes = 0;
    }
    out.push_str("\"\"\"");
    out
}

/// A JSON value as a Python literal.
pub fn py_value(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => (if *b { "True" } else { "False" }).into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_lit(s),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(py_value).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{}: {}", py_lit(k), py_value(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Every line of `s` as a Python comment.
fn commented(s: &str) -> String {
    s.replace("\r\n", "\n")
        .trim_end()
        .lines()
        .map(|l| {
            if l.is_empty() {
                "#".to_string()
            } else {
                format!("# {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One line of comment text (no line breaks get through).
fn comment_line(s: &str) -> String {
    format!("# {}", s.replace(['\r', '\n'], " "))
}

const PY_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// The names the generated code itself uses at the top level.
const RESERVED_NAMES: &[&str] = &[
    "pd",
    "os",
    "duckdb",
    "text",
    "create_engine",
    "URL",
    "json",
    "json_util",
    "requests",
    "neo4j",
    "warnings",
    "shlex",
    "ssl",
    "redis",
    "boto3",
    "pyodbc",
    "clickhouse_connect",
    "MongoClient",
    "GraphDatabase",
    "Cluster",
    "PlainTextAuthProvider",
    "dict_factory",
    "DCAwareRoundRobinPolicy",
    "InfluxDBClient",
    "InfluxDBClient2",
    "InfluxDBClient3",
    "CouchbaseCluster",
    "CosmosClient",
    "ClusterOptions",
    "PasswordAuthenticator",
    "adbc_driver_flightsql",
    "TypeDeserializer",
    "redis_frame",
    "http_frame",
    "qdrant_frame",
    "helixdb_frame",
    "chroma_frame",
    "re",
    "pinecone_frame",
    "PINECONE_DATA",
    "urllib",
    "milvus_frame",
    "weaviate_frame",
    "weaviate_graphql",
    "weaviate_grpc",
    "weaviate_search",
    "weaviate_aggregate",
    "weaviate_value",
    "weaviate_vector",
    "weaviate",
    "struct",
    "json_format",
    "dynamo_frame",
    "flight_frame",
    "dax_frame",
    "lancedb",
    "lancedb_frame",
    "faiss",
    "faiss_frame",
    "faiss_open",
    "faiss_stored",
    "azure",
    "display",
    "np",
    "betterproto",
    "Channel",
    "DbServiceStub",
    "ahnlich_frame",
    "ahnlich_value",
    "ahnlich_store",
    "ahnlich_query",
    "ahnlich_keyval",
    "ahnlich_metadata",
    "ahnlich_predicates",
    "ahnlich_algorithms",
    "AiServiceStub",
    "ahnlich_ai_query",
    "ahnlich_preprocess",
    "ahnlich_key",
];

/// Lowercase ASCII letters, digits and `_` (accents dropped), for a variable.
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        let c = fold(c);
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_end_matches('_').to_string();
    if out.is_empty() {
        "db".into()
    } else if out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("c_{out}")
    } else {
        out
    }
}

fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' | 'Á' | 'À' | 'Ä' | 'Â' | 'Ã' | 'Å' => 'a',
        'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' | 'Ó' | 'Ò' | 'Ö' | 'Ô' | 'Õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
        'ñ' | 'Ñ' => 'n',
        'ç' | 'Ç' => 'c',
        c => c,
    }
}

/// The environment variable for one of a connection's secrets.
pub fn env_var(connection: &str, what: &str) -> String {
    format!("DBINE_{}_{}", slug(connection).to_ascii_uppercase(), what)
}

/// SQLAlchemy's `text()` takes `:name` as a bind parameter: every other
/// one is escaped (`\:name`), as its own pattern finds them.
fn escape_binds(sql: &str, params: &HashSet<String>) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == ':' {
            let prev_ok =
                i == 0 || !(chars[i - 1] == ':' || chars[i - 1] == '\\' || word(chars[i - 1]));
            let mut j = i + 1;
            while j < chars.len() && word(chars[j]) {
                j += 1;
            }
            let is_bind = prev_ok && j > i + 1 && chars.get(j) != Some(&':');
            if is_bind && !params.contains(&chars[i + 1..j].iter().collect::<String>()) {
                out.push('\\');
            }
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// One client per connection.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Http {
    Elastic,
    OpenSearch,
    Solr,
    Couch,
    Qdrant,
    Chroma,
    Pinecone,
    Milvus,
    Weaviate,
    HelixDb,
}

/// What may follow `/indexes/<index>/` in a Pinecone read sent with `POST`:
/// the driver's read-only allowlist (crates/drivers/pinecone/src/readonly.rs,
/// `POST_READS`).
const PINECONE_POST_READS: &[&str] =
    &["query", "describe_index_stats", "vectors/fetch_by_metadata"];

/// A document index's reads (API 2026-07), after
/// `/indexes/<index>/namespaces/<namespace>/documents/`.
const PINECONE_DOCUMENT_READS: &[&str] = &["search", "fetch", "list"];

/// Where the Pinecone driver puts the tab's namespace when a request names
/// none (crates/drivers/pinecone/src/route.rs): in the body of these `POST`s
/// and in the query of these `GET`s, after `/indexes/<index>`.
const PINECONE_NAMESPACE_IN_BODY: &[&str] = &[
    "/query",
    "/vectors/upsert",
    "/vectors/update",
    "/vectors/delete",
    "/vectors/fetch_by_metadata",
];
const PINECONE_NAMESPACE_IN_QUERY: &[&str] = &["/vectors/fetch", "/vectors/list"];

/// The endpoints (after `/v2/vectordb/`) a Milvus read may name: the
/// driver's read-only allowlist (crates/drivers/milvus/src/readonly.rs,
/// `READS`).
const MILVUS_READS: &[&str] = &[
    "collections/list",
    "collections/has",
    "collections/describe",
    "collections/get_stats",
    "collections/get_load_state",
    "collections/get_compaction_state",
    "databases/list",
    "databases/describe",
    "partitions/list",
    "partitions/has",
    "partitions/get_stats",
    "indexes/list",
    "indexes/describe",
    "aliases/list",
    "aliases/describe",
    "entities/query",
    "entities/get",
    "entities/search",
    "entities/hybrid_search",
    "entities/advanced_search",
    "users/list",
    "users/describe",
    "roles/list",
    "roles/describe",
    "privilege_groups/list",
    "resource_groups/list",
    "resource_groups/describe",
    "jobs/import/list",
    "jobs/import/describe",
    "jobs/import/get_progress",
    "segments/describe",
    "quotacenter/describe",
    "requests/running/list",
    "snapshots/list",
    "snapshots/describe",
    "common/run_analyzer",
];

/// What may follow `/collections/<name>/` in a Qdrant read sent with
/// `POST`: the driver's read-only allowlist
/// (crates/drivers/qdrant/src/readonly.rs, `POST_READS`).
const QDRANT_POST_READS: &[&str] = &[
    "points",
    "points/scroll",
    "points/count",
    "points/query",
    "points/query/batch",
    "points/query/groups",
    "points/search",
    "points/search/batch",
    "points/search/groups",
    "points/search/matrix/pairs",
    "points/search/matrix/offsets",
    "points/recommend",
    "points/recommend/batch",
    "points/recommend/groups",
    "points/discover",
    "points/discover/batch",
    "facet",
];

/// What may follow `/collections/<c>/` in a Chroma read sent with `POST`:
/// the driver's read-only allowlist (crates/drivers/chroma/src/readonly.rs,
/// `POST_READS`).
const CHROMA_POST_READS: &[&str] = &["get", "query", "search"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// SQLAlchemy engine: `pd.read_sql(text(…), engine)`.
    Sa,
    /// A DB-API connection (pyodbc): `pd.read_sql(sql, conn)`.
    Dbapi,
    DuckDb,
    ClickHouse,
    Mongo,
    Redis,
    Cassandra,
    Neo4j,
    Influx1,
    Influx2,
    Influx3,
    Http(Http),
    Dynamo,
    Couchbase,
    Flight,
    /// Power BI's REST API (`executeQueries`) with azure-identity: `dax_frame`.
    PowerBi,
    /// LanceDB: DuckDB over the tables' Lance data (`lancedb_frame`), and
    /// LanceDB's own search for a vector search.
    Lance,
    /// Faiss index files read with `faiss` from PyPI: the console's reading
    /// commands through `faiss_frame` (`faiss.read_index`, then the search).
    Faiss,
    /// Ahnlich's DB service with ahnlich-client-py (grpclib): each read
    /// command as its request, awaited, `ahnlich_frame` of the last.
    Ahnlich,
    /// The AI proxy's service, the same way (its inputs are text or images).
    AhnlichAi,
    /// The client is set up but its queries need something the cell doesn't say.
    Cosmos,
    /// No client: the cells are commented.
    None,
}

/// What a connection adds to the setup cell and to the instructions.
struct Setup {
    kind: Kind,
    /// The Python lines that open it (assigning `var`).
    code: Vec<String>,
    packages: Vec<&'static str>,
    imports: Vec<&'static str>,
    helpers: Vec<&'static str>,
    /// (variable, what it holds).
    env: Vec<(String, String)>,
    /// What to set up instead (tunnels, cloud sign-in…), for the instructions.
    notes: Vec<String>,
    /// Kind::None: why.
    reason: Option<String>,
    /// Kind::Sa: the engine's URL, also what "Copiar cadena de conexión"
    /// writes as a SQLAlchemy URL (crate::connstring).
    sa: Option<SaUrl>,
}

impl Setup {
    fn new(kind: Kind) -> Self {
        Setup {
            kind,
            code: Vec::new(),
            packages: Vec::new(),
            imports: vec!["import os"],
            helpers: Vec::new(),
            env: Vec::new(),
            notes: Vec::new(),
            reason: None,
            sa: None,
        }
    }

    fn none(reason: impl Into<String>) -> Self {
        Setup {
            reason: Some(reason.into()),
            imports: Vec::new(),
            ..Setup::new(Kind::None)
        }
    }
}

/// Reads a secret from an environment variable (Python expression).
struct Secrets<'a> {
    c: &'a PyConn,
    env: Vec<(String, String)>,
}

impl Secrets<'_> {
    fn get(&mut self, what: &str, desc: &str, required: bool) -> String {
        let name = env_var(&self.c.name, what);
        if !self.env.iter().any(|(n, _)| *n == name) {
            self.env
                .push((name.clone(), format!("«{}»: {desc}", self.c.name)));
        }
        if required {
            format!("os.environ[{}]", py_lit(&name))
        } else {
            format!("os.environ.get({})", py_lit(&name))
        }
    }

    fn password(&mut self) -> String {
        let required = !self.c.username.is_empty();
        let desc = if self.c.username.is_empty() {
            "the password (optional)".to_string()
        } else {
            format!("the password of user `{}`", self.c.username)
        };
        self.get("PASSWORD", &desc, required)
    }

    /// The user: the connection's, else (from a secret manager) a variable.
    fn user(&mut self) -> Option<String> {
        if !self.c.username.is_empty() {
            Some(py_lit(&self.c.username))
        } else if self.c.secret_fields.iter().any(|f| f == "username") {
            Some(self.get("USER", "the user name", true))
        } else {
            None
        }
    }
}

/// `name=value` arguments, without the ones that are None.
fn kwargs(args: &[(&str, Option<String>)]) -> String {
    args.iter()
        .filter_map(|(k, v)| v.as_ref().map(|v| format!("{k}={v}")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A SQLAlchemy `URL.create(…)` and its `connect_args`. The values are
/// Python expressions: literals (`py_lit`, numbers) or reads of an
/// environment variable (`os.environ[…]`, `os.environ.get(…)`).
#[derive(Debug, Clone, PartialEq)]
pub struct SaUrl {
    pub drivername: String,
    pub args: Vec<(String, String)>,
    pub query: Vec<(String, String)>,
    pub connect_args: Vec<(String, String)>,
}

/// The setup lines of a SQLAlchemy engine, and its URL.
struct SaEngine {
    lines: Vec<String>,
    url: SaUrl,
}

/// `create_engine(URL.create(…))`, one argument per line.
fn sa_engine(
    var: &str,
    drivername: &str,
    args: &[(&str, Option<String>)],
    query: &[(&str, String)],
    connect_args: &[(&str, String)],
) -> SaEngine {
    let url = SaUrl {
        drivername: drivername.to_string(),
        args: args
            .iter()
            .filter_map(|(k, v)| v.as_ref().map(|v| (k.to_string(), v.clone())))
            .collect(),
        query: query
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        connect_args: connect_args
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    };
    let mut lines = vec![
        format!("{var} = create_engine("),
        "    URL.create(".to_string(),
        format!("        {},", py_lit(drivername)),
    ];
    for (k, v) in args.iter().filter_map(|(k, v)| v.as_ref().map(|v| (k, v))) {
        lines.push(format!("        {k}={v},"));
    }
    if !query.is_empty() {
        let q: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{}: {}", py_lit(k), py_lit(v)))
            .collect();
        lines.push(format!("        query={{{}}},", q.join(", ")));
    }
    lines.push("    ),".into());
    if !connect_args.is_empty() {
        let a: Vec<String> = connect_args
            .iter()
            .map(|(k, v)| format!("{}: {v}", py_lit(k)))
            .collect();
        lines.push(format!("    connect_args={{{}}},", a.join(", ")));
    }
    lines.push(")".into());
    SaEngine { lines, url }
}

/// The SQLAlchemy URL the Python export uses for a connection, if it uses
/// one (crate::connstring writes it as a URL string).
pub fn sqlalchemy_url(c: &PyConn) -> Option<SaUrl> {
    setup_for(c, "engine").sa
}

fn some_lit(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| py_lit(s))
}

fn port_arg(c: &PyConn) -> Option<String> {
    (c.port() != 0).then(|| c.port().to_string())
}

/// `{value}` when an ODBC attribute value needs quoting.
pub(crate) fn odbc_value(v: &str) -> String {
    if v.contains([';', '{', '}']) || v.starts_with(' ') || v.ends_with(' ') {
        format!("{{{}}}", v.replace('}', "}}"))
    } else {
        v.to_string()
    }
}

/// The base URL of an HTTP engine: its host when it's a URL, else built.
pub(crate) fn http_base(c: &PyConn) -> String {
    if let Some((scheme, rest)) = c
        .host
        .trim_end_matches('/')
        .split_once("://")
        .filter(|(s, _)| *s == "http" || *s == "https")
    {
        // As the driver does: the ones on the Elasticsearch crate's
        // `http::base_url` (and InfluxDB's) add the port field to a URL
        // without one; CouchDB and Cosmos DB take the URL as typed.
        let adds_port = matches!(
            c.driver.as_str(),
            "elasticsearch"
                | "opensearch"
                | "opendistro"
                | "solr"
                | "qdrant"
                | "chroma"
                | "pinecone"
                | "milvus"
                | "weaviate"
                | "helixdb"
                | "influxdb"
                | "influxdb3"
        );
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
        let has_port = authority
            .rsplit_once(']')
            .map_or(authority, |(_, r)| r)
            .contains(':');
        if adds_port && c.port != 0 && !has_port {
            let path = if path.is_empty() {
                String::new()
            } else {
                format!("/{path}")
            };
            return format!("{scheme}://{authority}:{}{path}", c.port);
        }
        format!("{scheme}://{rest}")
    } else {
        let scheme = if c.encrypt { "https" } else { "http" };
        let host = if c.host.is_empty() {
            "localhost"
        } else {
            &c.host
        };
        match c.port() {
            0 => format!("{scheme}://{host}"),
            p => format!("{scheme}://{host}:{p}"),
        }
    }
}

fn sign_in_notes(c: &PyConn, s: &mut Setup) {
    let name = &c.name;
    match c.auth.as_deref() {
        Some("aws_iam") => s.notes.push(format!(
            "«{name}» signs in with AWS IAM in DBine: generate an auth token (`boto3.client(\"rds\").generate_db_auth_token(…)`) and put it in the password variable."
        )),
        Some("gcp_iam") => s.notes.push(format!("«{name}» signs in with Google Cloud IAM in DBine: put an access token (`gcloud auth print-access-token`) in the password variable.")),
        // Power BI's export signs in with azure-identity itself.
        _ if c.driver == "powerbi" => {}
        Some("azure_entra") | Some("entra") | Some("entra_interactive") | Some("entra_password") | Some("entra_sp") | Some("entra_token") => s.notes.push(format!(
            "«{name}» signs in with Microsoft Entra ID in DBine: put an access token for the database in the password variable, or sign in the way your client library supports."
        )),
        Some("kerberos") | Some("x509") | Some("aws") | Some("oidc") | Some("ldap") => {
            s.notes.push(format!("«{name}» signs in with {} in DBine: configure that sign-in for the Python client (the code below uses a user and password).", c.auth.as_deref().unwrap_or("")))
        }
        _ => {}
    }
    if c.secret_fields.iter().any(|f| f != "username") {
        s.notes.push(format!("«{name}» reads its secrets from a secret manager in DBine: fill the variables from there (the export doesn't say where they are)."));
    }
    if let Some(t) = &c.tunnel {
        let target = format!(
            "{}:{}",
            if c.host.is_empty() {
                "localhost"
            } else {
                &c.host
            },
            c.port()
        );
        let at = if t.user.is_empty() {
            t.host.clone()
        } else {
            format!("{}@{}", t.user, t.host)
        };
        s.notes.push(format!(
            "«{name}» goes through an SSH tunnel in DBine: open one first (`ssh -N -L {p}:{target} {at} -p {sp}`) and change its host to `localhost` and port to `{p}` below.",
            p = c.port(),
            sp = t.port
        ));
    }
    if c.odbc_extra {
        s.notes.push(format!("«{name}» has extra ODBC attributes in DBine; they aren't copied (they may hold credentials): add the ones it needs."));
    }
}

fn aws_notes(c: &PyConn, s: &mut Setup) {
    match c.auth.as_deref() {
        Some("keys") => {
            for (v, d) in [("AWS_ACCESS_KEY_ID", "the AWS access key"), ("AWS_SECRET_ACCESS_KEY", "the AWS secret key"), ("AWS_SESSION_TOKEN", "the session token, if any")] {
                s.env.push((v.to_string(), format!("«{}»: {d}", c.name)));
            }
        }
        Some("profile") => s.notes.push(format!(
            "«{}» uses the AWS profile `{}`: boto3 reads it from `~/.aws` (or set `AWS_PROFILE`).",
            c.name,
            c.opt("profile").or(c.opt("aws_profile")).unwrap_or("default")
        )),
        _ => s.notes.push(format!("«{}» uses the default AWS credentials (environment, `~/.aws`, instance role): boto3 finds them the same way.", c.name)),
    }
}

fn gcp_notes(c: &PyConn, s: &mut Setup) {
    s.notes.push(format!(
        "«{}» uses Google Cloud credentials: run `gcloud auth application-default login` or set `GOOGLE_APPLICATION_CREDENTIALS` to a service-account file.",
        c.name
    ));
}

/// The client for a connection, assigned to `var`.
fn setup_for(c: &PyConn, var: &str) -> Setup {
    let mut sec = Secrets { c, env: Vec::new() };
    let mut s = setup_inner(c, var, &mut sec);
    if s.kind != Kind::None {
        sign_in_notes(c, &mut s);
    }
    let mut env = sec.env;
    env.append(&mut s.env);
    s.env = env;
    s
}

fn setup_inner(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let host = some_lit(&c.host);
    let db = some_lit(&c.database);
    let id = c.driver.as_str();
    let sa_imports = vec![
        "import os",
        "from sqlalchemy import URL, create_engine, text",
    ];
    let sa = |packages: Vec<&'static str>, e: SaEngine| Setup {
        packages,
        code: e.lines,
        sa: Some(e.url),
        imports: sa_imports.clone(),
        ..Setup::new(Kind::Sa)
    };

    // Engines with their own way of naming the server first.
    match id {
        "sqlite" => return sa(vec![], sa_engine(var, "sqlite", &[("database", db.or(host))], &[], &[])),
        "libsql" => {
            let h = c.host.trim_start_matches("libsql://").trim_start_matches("https://").trim_end_matches('/').to_string();
            let token = sec.get("AUTH_TOKEN", "the auth token", false);
            return sa(vec!["sqlalchemy-libsql"], sa_engine(var, "sqlite+libsql", &[("host", some_lit(&h))], &[("secure", "true".into())], &[("auth_token", token)]));
        }
        "duckdb" => {
            let mut st = Setup { packages: vec!["duckdb"], imports: vec!["import duckdb"], ..Setup::new(Kind::DuckDb) };
            st.code.push(format!("{var} = duckdb.connect({}, read_only=True)", py_lit(&c.host)));
            return st;
        }
        "lancedb" => return lance_setup(c, var, sec),
        "faiss" => return faiss_setup(c, var),
        "duckdb_files" => {
            return Setup::none("DBine shows the files of a folder as its tables: read them in a DataFrame SQL cell instead (`read_csv`, `read_parquet`…)")
        }
        "bigquery" => {
            let mut st = sa(vec!["sqlalchemy-bigquery"], sa_engine(var, "bigquery", &[("host", c.opt("project_id").map(py_lit)), ("database", db)], &[], &[]));
            gcp_notes(c, &mut st);
            return st;
        }
        "spanner" => {
            let path = format!("projects/{}/instances/{}/databases/{}", c.opt("project_id").unwrap_or(""), c.opt("instance").unwrap_or(""), c.database);
            let mut st = sa(vec!["sqlalchemy-spanner"], sa_engine(var, "spanner+spanner", &[("database", Some(py_lit(&path)))], &[], &[]));
            gcp_notes(c, &mut st);
            return st;
        }
        "athena" => {
            let region = c.opt("region").unwrap_or("us-east-1");
            let mut q = Vec::new();
            if let Some(o) = c.opt("output_location") {
                q.push(("s3_staging_dir", o.to_string()));
            }
            if let Some(w) = c.opt("workgroup") {
                q.push(("work_group", w.to_string()));
            }
            let args = [("host", Some(py_lit(&format!("athena.{region}.amazonaws.com")))), ("port", Some("443".into())), ("database", db)];
            let mut st = sa(vec!["pyathena[sqlalchemy]"], sa_engine(var, "awsathena+rest", &args, &q, &[]));
            aws_notes(c, &mut st);
            return st;
        }
        "snowflake" => {
            let database = match c.opt("schema") {
                Some(sc) if !c.database.is_empty() => format!("{}/{sc}", c.database),
                _ => c.database.clone(),
            };
            let mut q = Vec::new();
            for k in ["warehouse", "role"] {
                if let Some(v) = c.opt(k) {
                    q.push((k, v.to_string()));
                }
            }
            if c.auth.as_deref() == Some("keypair") {
                let mut st = sa(vec!["snowflake-sqlalchemy"], sa_engine(var, "snowflake", &[("username", sec.user()), ("host", c.opt("account").map(py_lit)), ("database", some_lit(&database))], &q, &[("private_key_file", sec.get("PRIVATE_KEY_FILE", "the path of the private key file", true))]));
                st.notes.push(format!("«{}» signs in with a key pair in DBine: put the key in a file and its path in the variable (DBine doesn't export the key).", c.name));
                return st;
            }
            let token = sec.get("TOKEN", "the programmatic access token (PAT)", true);
            return sa(vec!["snowflake-sqlalchemy"], sa_engine(var, "snowflake", &[("username", sec.user()), ("password", Some(token)), ("host", c.opt("account").map(py_lit)), ("database", some_lit(&database))], &q, &[]));
        }
        "databricks" | "azure_databricks" => {
            let wh = c.opt("warehouse").unwrap_or("");
            let http_path = if wh.starts_with('/') || wh.is_empty() { wh.to_string() } else { format!("/sql/1.0/warehouses/{wh}") };
            let mut q = vec![("http_path", http_path)];
            if !c.database.is_empty() {
                q.push(("catalog", c.database.clone()));
            }
            if let Some(sc) = c.opt("schema") {
                q.push(("schema", sc.to_string()));
            }
            let token = sec.get("TOKEN", "a personal access token", true);
            let h = c.host.trim_start_matches("https://").trim_end_matches('/').to_string();
            let mut st = sa(vec!["databricks-sqlalchemy"], sa_engine(var, "databricks", &[("username", Some(py_lit("token"))), ("password", Some(token)), ("host", some_lit(&h))], &q, &[]));
            if !matches!(c.auth.as_deref(), None | Some("pat")) {
                st.notes.push(format!("«{}» signs in with a service principal or OAuth in DBine: the code below uses a personal access token instead.", c.name));
            }
            return st;
        }
        "trino" | "starburst" | "presto" => {
            let database = match c.opt("schema") {
                Some(sc) if !c.database.is_empty() => format!("{}/{sc}", c.database),
                _ => c.database.clone(),
            };
            let (driver, pkg) = if id == "presto" { ("presto", "pyhive[presto]") } else { ("trino", "trino[sqlalchemy]") };
            let pw = c.encrypt.then(|| sec.password());
            let q: Vec<(&str, String)> = if c.encrypt && id != "presto" { vec![("http_scheme", "https".into())] } else { vec![] };
            return sa(vec![pkg], sa_engine(var, driver, &[("username", sec.user()), ("password", pw), ("host", host), ("port", port_arg(c)), ("database", some_lit(&database))], &q, &[]));
        }
        "oracle" | "oracle_adb" => {
            let user = sec.user();
            let pw = sec.password();
            if id == "oracle_adb" || c.opt("connect_by").is_some_and(|b| b != "service" && b != "sid") {
                let dsn = c.opt("connect_descriptor").or(c.opt("adb_service")).unwrap_or("");
                let mut ca = vec![("user", user.unwrap_or_else(|| "None".into())), ("password", pw), ("dsn", py_lit(dsn))];
                if let Some(w) = c.opt("wallet_dir") {
                    ca.push(("config_dir", py_lit(w)));
                    ca.push(("wallet_location", py_lit(w)));
                    ca.push(("wallet_password", sec.get("WALLET_PASSWORD", "the wallet's password", true)));
                }
                let mut st = sa(vec!["oracledb"], sa_engine(var, "oracle+oracledb", &[], &[], &ca));
                if dsn.is_empty() {
                    st.notes.push(format!("«{}» connects with a TNS alias in DBine: write the descriptor or alias in `dsn` (and set `TNS_ADMIN`).", c.name));
                }
                return st;
            }
            let (database, q) = if c.opt("connect_by") == Some("sid") {
                (c.opt("service").map(py_lit), vec![])
            } else {
                (None, c.opt("service").map(|sv| vec![("service_name", sv.to_string())]).unwrap_or_default())
            };
            return sa(vec!["oracledb"], sa_engine(var, "oracle+oracledb", &[("username", user), ("password", Some(pw)), ("host", host), ("port", port_arg(c)), ("database", database)], &q, &[]));
        }
        "cosmosdb" => {
            let mut st = Setup { packages: vec!["azure-cosmos"], imports: vec!["import os", "from azure.cosmos import CosmosClient"], ..Setup::new(Kind::Cosmos) };
            let key = sec.get("ACCOUNT_KEY", "the account key", true);
            st.code.push(format!("{var} = CosmosClient({}, credential={key}).get_database_client({})", py_lit(&http_base(c)), py_lit(&c.database)));
            return st;
        }
        "couchbase" => {
            let mut st = Setup {
                packages: vec!["couchbase"],
                imports: vec!["import os", "from couchbase.auth import PasswordAuthenticator", "from couchbase.cluster import Cluster as CouchbaseCluster", "from couchbase.options import ClusterOptions"],
                ..Setup::new(Kind::Couchbase)
            };
            let scheme = if c.encrypt { "couchbases" } else { "couchbase" };
            let user = sec.user().unwrap_or_else(|| py_lit(""));
            let pw = sec.password();
            st.code.push(format!("{var} = CouchbaseCluster({}, ClusterOptions(PasswordAuthenticator({user}, {pw})))", py_lit(&format!("{scheme}://{}", c.host))));
            return st;
        }
        "dynamodb" => {
            let mut st = Setup { packages: vec!["boto3"], imports: vec!["import boto3", "from boto3.dynamodb.types import TypeDeserializer"], helpers: vec![DYNAMO_HELPER], ..Setup::new(Kind::Dynamo) };
            let session = match (c.auth.as_deref(), c.opt("profile")) {
                (Some("profile"), Some(p)) => format!("boto3.Session(profile_name={})", py_lit(p)),
                _ => "boto3.Session()".into(),
            };
            st.code.push(format!(
                "{var} = {session}.client({})",
                kwargs(&[("service_name", Some(py_lit("dynamodb"))), ("region_name", c.opt("region").map(py_lit)), ("endpoint_url", c.opt("endpoint_url").map(py_lit))])
            ));
            aws_notes(c, &mut st);
            return st;
        }
        "flightsql" | "dremio" => {
            let mut st = Setup { packages: vec!["adbc-driver-flightsql", "pyarrow"], imports: vec!["import os", "import adbc_driver_flightsql.dbapi"], helpers: vec![FLIGHT_HELPER], ..Setup::new(Kind::Flight) };
            let port = if id == "dremio" { 32010 } else { c.port() };
            let scheme = if c.encrypt { "grpc+tls" } else { "grpc" };
            let mut kw = Vec::new();
            if let Some(u) = sec.user() {
                kw.push(format!("\"username\": {u}"));
                kw.push(format!("\"password\": {}", sec.password()));
            } else {
                kw.push(format!("\"adbc.flight.sql.authorization_header\": \"Bearer \" + {}", sec.get("TOKEN", "the access token", true)));
            }
            st.code.push(format!("{var} = adbc_driver_flightsql.dbapi.connect({}, db_kwargs={{{}}})", py_lit(&format!("{scheme}://{}:{port}", c.host)), kw.join(", ")));
            if id == "dremio" {
                st.notes.push(format!("«{}»: DBine uses Dremio's REST API; Python uses its Arrow Flight port (32010 by default): change it below if yours is another.", c.name));
            }
            return st;
        }
        "clickhouse" | "timeplus" => {
            let mut st = Setup { packages: vec!["clickhouse-connect"], imports: vec!["import os", "import clickhouse_connect"], ..Setup::new(Kind::ClickHouse) };
            let pw = sec.password();
            st.code.push(format!(
                "{var} = clickhouse_connect.get_client({})",
                kwargs(&[("host", host), ("port", port_arg(c)), ("username", sec.user()), ("password", Some(pw)), ("database", db), ("secure", c.encrypt.then(|| "True".into()))])
            ));
            return st;
        }
        "mongodb" | "documentdb" | "ferretdb" => {
            let mut st = Setup { packages: vec!["pymongo"], imports: vec!["import os", "from pymongo import MongoClient"], ..Setup::new(Kind::Mongo) };
            let uri = c.host.starts_with("mongodb://") || c.host.starts_with("mongodb+srv://");
            let user = sec.user();
            let pw = user.is_some().then(|| sec.password());
            let args = kwargs(&[
                ("host", host),
                ("port", if uri { None } else { port_arg(c) }),
                ("username", user),
                ("password", pw),
                ("authSource", c.opt("auth_source").map(py_lit)),
                ("replicaSet", c.opt("replica_set").map(py_lit)),
                ("tls", c.encrypt.then(|| "True".into())),
            ]);
            st.code.push(format!("{var} = MongoClient({args})[{}]", py_lit(if c.database.is_empty() { "test" } else { &c.database })));
            if id == "documentdb" {
                st.notes.push(format!("«{}» is Amazon DocumentDB: it needs TLS with Amazon's CA bundle (`tlsCAFile=…`) and `retryWrites=False`.", c.name));
            }
            return st;
        }
        "redis" | "valkey" | "dragonfly" => {
            let mut st = Setup { packages: vec!["redis"], imports: vec!["import os", "import shlex", "import redis"], helpers: vec![REDIS_HELPER], ..Setup::new(Kind::Redis) };
            let pw = sec.password();
            st.code.push(format!(
                "{var} = redis.Redis({})",
                kwargs(&[
                    ("host", host),
                    ("port", port_arg(c)),
                    ("db", Some(c.database.parse::<u32>().unwrap_or(0).to_string())),
                    ("username", sec.user()),
                    ("password", Some(pw)),
                    ("ssl", c.encrypt.then(|| "True".into())),
                    ("decode_responses", Some("True".into())),
                ])
            ));
            return st;
        }
        "cassandra" | "scylladb" | "keyspaces" => {
            let mut st = Setup {
                packages: vec!["cassandra-driver"],
                imports: vec!["import os", "from cassandra.auth import PlainTextAuthProvider", "from cassandra.cluster import Cluster", "from cassandra.query import dict_factory"],
                ..Setup::new(Kind::Cassandra)
            };
            let tls = c.encrypt || id == "keyspaces";
            let mut args = vec![format!("[{}]", py_lit(&c.host)), format!("port={}", c.port())];
            if let Some(u) = sec.user() {
                args.push(format!("auth_provider=PlainTextAuthProvider({u}, {})", sec.password()));
            }
            if tls {
                st.imports.push("import ssl");
                args.push("ssl_context=ssl.create_default_context()".into());
            }
            if let Some(dc) = c.opt("datacenter") {
                st.imports.push("from cassandra.policies import DCAwareRoundRobinPolicy");
                args.push(format!("load_balancing_policy=DCAwareRoundRobinPolicy(local_dc={})", py_lit(dc)));
            }
            st.code.push(format!("{var} = Cluster({}).connect({})", args.join(", "), if c.database.is_empty() { String::new() } else { py_lit(&c.database) }));
            st.code.push(format!("{var}.row_factory = dict_factory"));
            if id == "keyspaces" {
                st.notes.push(format!("«{}» is Amazon Keyspaces: it needs TLS with Amazon's certificate (load it into the SSL context) and service-specific credentials.", c.name));
            }
            return st;
        }
        "neo4j" | "memgraph" | "neptune" => {
            let mut st = Setup { packages: vec!["neo4j"], imports: vec!["import os", "import neo4j", "from neo4j import GraphDatabase"], ..Setup::new(Kind::Neo4j) };
            let scheme = match (id, c.encrypt || id == "neptune") {
                ("neo4j", true) => "neo4j+s",
                ("neo4j", false) => "neo4j",
                (_, true) => "bolt+s",
                (_, false) => "bolt",
            };
            let auth = match sec.user() {
                Some(u) if id != "neptune" => format!("({u}, {})", sec.password()),
                _ => "None".into(),
            };
            st.code.push(format!("{var} = GraphDatabase.driver({}, auth={auth})", py_lit(&format!("{scheme}://{}:{}", c.host, c.port()))));
            if id == "neptune" && c.opt("iam") == Some("true") {
                st.notes.push(format!("«{}» signs in to Neptune with IAM in DBine: the driver needs a SigV4 auth token (see AWS's Neptune openCypher Bolt docs).", c.name));
            }
            return st;
        }
        "influxdb1" => {
            let mut st = Setup { packages: vec!["influxdb"], imports: vec!["import os", "from influxdb import InfluxDBClient"], ..Setup::new(Kind::Influx1) };
            let pw = sec.password();
            st.code.push(format!(
                "{var} = InfluxDBClient({})",
                kwargs(&[("host", host), ("port", port_arg(c)), ("username", sec.user()), ("password", Some(pw)), ("database", db), ("ssl", c.encrypt.then(|| "True".into()))])
            ));
            return st;
        }
        "influxdb" => {
            let mut st = Setup { packages: vec!["influxdb-client"], imports: vec!["import os", "from influxdb_client import InfluxDBClient as InfluxDBClient2"], ..Setup::new(Kind::Influx2) };
            let token = sec.get("TOKEN", "the API token", true);
            st.code.push(format!("{var} = InfluxDBClient2({})", kwargs(&[("url", Some(py_lit(&http_base(c)))), ("token", Some(token)), ("org", c.opt("org").map(py_lit))])));
            return st;
        }
        "influxdb3" => {
            let mut st = Setup { packages: vec!["influxdb3-python"], imports: vec!["import os", "from influxdb_client_3 import InfluxDBClient3"], ..Setup::new(Kind::Influx3) };
            let token = sec.get("TOKEN", "the token", true);
            st.code.push(format!("{var} = InfluxDBClient3({})", kwargs(&[("host", Some(py_lit(&http_base(c)))), ("token", Some(token)), ("database", db)])));
            return st;
        }
        "chroma" => {
            let mut st = Setup {
                packages: vec!["requests"],
                imports: vec!["import os", "import re", "import urllib.parse", "import requests"],
                helpers: vec![CHROMA_HELPER],
                ..Setup::new(Kind::Http(Http::Chroma))
            };
            st.code.push(format!("{var} = requests.Session()"));
            st.code.push(format!("{var}.base_url = {}", py_lit(&http_base(c))));
            // Empty: the key's own, from /auth/identity, as the driver does.
            let or_none = |v: Option<&str>| v.map(str::trim).filter(|v| !v.is_empty()).map_or("None".to_string(), py_lit);
            st.code.push(format!("{var}.tenant = {}", or_none(c.opt("tenant"))));
            st.code.push(format!("{var}.database = {}", or_none(Some(c.database.as_str()))));
            // A server without a key doesn't ask for one.
            st.code.push(format!("if {}:", sec.get("API_KEY", "the API key or token (optional)", false)));
            let key = sec.get("API_KEY", "the API key or token (optional)", true);
            if c.opt("auth_header") == Some("authorization") {
                st.code.push(format!("    {var}.headers[\"Authorization\"] = \"Bearer \" + {key}"));
            } else {
                st.code.push(format!("    {var}.headers[\"X-Chroma-Token\"] = {key}"));
            }
            return st;
        }
        "helixdb" => {
            let mut st = Setup {
                packages: vec!["requests"],
                imports: vec!["import os", "import requests"],
                helpers: vec![HELIXDB_HELPER],
                ..Setup::new(Kind::Http(Http::HelixDb))
            };
            st.code.push(format!("{var} = requests.Session()"));
            st.code.push(format!("{var}.base_url = {}", py_lit(&http_base(c))));
            // Helix Cloud's key; a local server asks for none.
            st.code.push(format!("if {}:", sec.get("API_KEY", "the Helix Cloud API key (optional)", false)));
            st.code.push(format!(
                "    {var}.headers[\"Authorization\"] = \"Bearer \" + {}",
                sec.get("API_KEY", "the Helix Cloud API key (optional)", true)
            ));
            if let Some(db) = c.opt("database_id").map(str::trim).filter(|d| !d.is_empty()) {
                st.code.push(format!("{var}.headers[\"X-Helix-Database-Id\"] = {}", py_lit(db)));
            }
            return st;
        }
        "pinecone" => return pinecone_setup(c, var, sec),
        "milvus" => return milvus_setup(c, var, sec),
        "weaviate" => {
            let mut st = Setup {
                packages: vec!["requests"],
                imports: vec!["import os", "import requests"],
                helpers: vec![WEAVIATE_HELPER],
                ..Setup::new(Kind::Http(Http::Weaviate))
            };
            st.code.push(format!("{var} = requests.Session()"));
            st.code.push(format!("{var}.base_url = {}", py_lit(&http_base(c))));
            // An API key or an OIDC token, as a bearer token; a server with
            // anonymous access asks for none.
            st.code.push(format!("if {}:", sec.get("API_KEY", "the API key or OIDC token (optional)", false)));
            st.code.push(format!(
                "    {var}.headers[\"Authorization\"] = \"Bearer \" + {}",
                sec.get("API_KEY", "the API key or OIDC token (optional)", true)
            ));
            // Its gRPC API, where the SEARCH and AGGREGATE cells go.
            let (host, port) = weaviate_grpc_address(c);
            st.code.push(format!(
                "{var}.grpc_address = ({}, {port})  # Weaviate's gRPC API: the SEARCH and AGGREGATE cells",
                py_lit(&host)
            ));
            return st;
        }
        "elasticsearch" | "opensearch" | "opendistro" | "solr" | "couchdb" | "qdrant" => {
            let flavor = match id {
                "solr" => Http::Solr,
                "couchdb" => Http::Couch,
                "elasticsearch" => Http::Elastic,
                "qdrant" => Http::Qdrant,
                _ => Http::OpenSearch,
            };
            let helper = if flavor == Http::Qdrant { QDRANT_HELPER } else { HTTP_HELPER };
            let mut st = Setup { packages: vec!["requests"], imports: vec!["import os", "import requests"], helpers: vec![helper], ..Setup::new(Kind::Http(flavor)) };
            st.code.push(format!("{var} = requests.Session()"));
            st.code.push(format!("{var}.base_url = {}", py_lit(&http_base(c))));
            if flavor == Http::Qdrant {
                // A server without a key doesn't ask for one.
                st.code.push(format!("if {}:", sec.get("API_KEY", "the API key (optional)", false)));
                st.code.push(format!("    {var}.headers[\"api-key\"] = {}", sec.get("API_KEY", "the API key (optional)", true)));
            } else if let Some(u) = sec.user() {
                st.code.push(format!("{var}.auth = ({u}, {})", sec.password()));
            } else if matches!(flavor, Http::Elastic | Http::OpenSearch) {
                st.code.push(format!("{var}.headers[\"Authorization\"] = \"ApiKey \" + {}", sec.get("API_KEY", "the API key", true)));
            }
            if c.opt("cloud_id").is_some() {
                st.notes.push(format!("«{}» connects with an Elastic Cloud ID in DBine: write the deployment's Elasticsearch URL in `base_url`.", c.name));
            }
            return st;
        }
        "dsql" => {
            let pw = sec.get("PASSWORD", "an IAM auth token", true);
            let mut st = sa(vec!["psycopg[binary]"], sa_engine(var, "postgresql+psycopg", &[("username", Some(py_lit(if c.username.is_empty() { "admin" } else { &c.username }))), ("password", Some(pw)), ("host", host), ("port", port_arg(c)), ("database", Some(py_lit("postgres")))], &[("sslmode", "require".into())], &[]));
            st.notes.push(format!("«{}» is Aurora DSQL: generate an auth token (`boto3.client(\"dsql\").generate_db_connect_admin_auth_token(…)`) and put it in its variable.", c.name));
            return st;
        }
        "powerbi" => return powerbi_setup(c, var, sec),
        "ahnlich" => return ahnlich_setup(c, var, sec),
        "ahnlich-ai" => return ahnlich_setup(c, var, sec),
        "iotdb" | "timechodb" => return Setup::none("DBine reads IoTDB through its REST API; the Python client (apache-iotdb) uses the session port and another API: write that query by hand"),
        "ksqldb" => return Setup::none("ksqlDB has no maintained Python client: post the statement to its REST API (`/query-stream`) with requests"),
        "orientdb" => return Setup::none("OrientDB has no maintained Python client for its current versions: run the query through its REST API with requests"),
        "etcd" => return Setup::none("DBine's etcd commands have no direct Python equivalent: use the etcd3 package's get/get_prefix"),
        "kdb" => return Setup::none("KDB+ in Python is KX's pykx: open `pykx.SyncQConnection(host, port, username=…, password=…)` and run the q text with it (`.pd()` gives a DataFrame)"),
        "cloudera" => return Setup::none("Cloudera Data Warehouse connects over HTTP with an HTTP path: set up impyla's or pyhive's HTTP transport for it"),
        _ => {}
    }

    // ODBC engines: a SQLAlchemy dialect where there is a maintained one, else pyodbc.
    if c.is_odbc() {
        let with = |drivername: &str, pkgs: Vec<&'static str>, sec: &mut Secrets| -> Setup {
            let user = sec.user();
            let pw = sec.password();
            sa(
                pkgs,
                sa_engine(
                    var,
                    drivername,
                    &[
                        ("username", user),
                        ("password", Some(pw)),
                        ("host", host.clone()),
                        ("port", port_arg(c)),
                        ("database", db.clone()),
                    ],
                    &[],
                    &[],
                ),
            )
        };
        return match id {
            "db2" | "db2i" | "db2zos" => with("db2+ibm_db", vec!["ibm-db-sa"], sec),
            "teradata" => with("teradatasql", vec!["teradatasqlalchemy"], sec),
            "vertica" => with(
                "vertica+vertica_python",
                vec!["sqlalchemy-vertica-python"],
                sec,
            ),
            "exasol" => with("exa+websocket", vec!["sqlalchemy-exasol"], sec),
            "hive" | "spark" | "kyuubi" => with("hive", vec!["pyhive[hive_pure_sasl]"], sec),
            "impala" => with("impala", vec!["impyla"], sec),
            "monetdb" => with("monetdb", vec!["sqlalchemy-monetdb"], sec),
            "iris" | "cache" => with("iris", vec!["sqlalchemy-iris"], sec),
            _ => odbc_setup(c, var, sec),
        };
    }

    match c.dialect.as_str() {
        "postgres" => {
            // The same sslmode as DBine's copied connection strings.
            let q: Vec<(&str, String)> = libpq_sslmode(&c.tls, false)
                .map(|m| vec![("sslmode", m)])
                .unwrap_or_default();
            let user = sec.user();
            let pw = sec.password();
            sa(
                vec!["psycopg[binary]"],
                sa_engine(
                    var,
                    "postgresql+psycopg",
                    &[
                        ("username", user),
                        ("password", Some(pw)),
                        ("host", host),
                        ("port", port_arg(c)),
                        ("database", db),
                    ],
                    &q,
                    &[],
                ),
            )
        }
        "mysql" => {
            let user = sec.user();
            let pw = sec.password();
            let ca: Vec<(&str, String)> = if c.encrypt {
                vec![("ssl", "{}".into())]
            } else {
                vec![]
            };
            sa(
                vec!["pymysql"],
                sa_engine(
                    var,
                    "mysql+pymysql",
                    &[
                        ("username", user),
                        ("password", Some(pw)),
                        ("host", host),
                        ("port", port_arg(c)),
                        ("database", db),
                    ],
                    &[],
                    &ca,
                ),
            )
        }
        "mssql" => {
            let user = sec.user();
            let pw = sec.password();
            sa(
                vec!["pymssql"],
                sa_engine(
                    var,
                    "mssql+pymssql",
                    &[
                        ("username", user),
                        ("password", Some(pw)),
                        ("host", host),
                        ("port", port_arg(c)),
                        ("database", db),
                    ],
                    &[],
                    &[],
                ),
            )
        }
        _ => match id {
            "hana" => {
                let user = sec.user();
                let pw = sec.password();
                let q: Vec<(&str, String)> = if c.encrypt {
                    vec![("encrypt", "true".into())]
                } else {
                    vec![]
                };
                sa(
                    vec!["sqlalchemy-hana", "hdbcli"],
                    sa_engine(
                        var,
                        "hana+hdbcli",
                        &[
                            ("username", user),
                            ("password", Some(pw)),
                            ("host", host),
                            ("port", port_arg(c)),
                            ("database", db),
                        ],
                        &q,
                        &[],
                    ),
                )
            }
            "firebird" => {
                let user = sec.user();
                let pw = sec.password();
                sa(
                    vec!["sqlalchemy-firebird"],
                    sa_engine(
                        var,
                        "firebird+firebird",
                        &[
                            ("username", user),
                            ("password", Some(pw)),
                            ("host", host),
                            ("port", port_arg(c)),
                            ("database", db),
                        ],
                        &[],
                        &[],
                    ),
                )
            }
            "drill" => {
                let user = sec.user();
                let pw = user.is_some().then(|| sec.password());
                let q = vec![(
                    "use_ssl",
                    if c.encrypt { "True" } else { "False" }.to_string(),
                )];
                sa(
                    vec!["sqlalchemy-drill"],
                    sa_engine(
                        var,
                        "drill+sadrill",
                        &[
                            ("username", user),
                            ("password", pw),
                            ("host", host),
                            ("port", port_arg(c)),
                            ("database", db),
                        ],
                        &q,
                        &[],
                    ),
                )
            }
            "phoenix" | "avatica" => sa(
                vec!["phoenixdb"],
                sa_engine(
                    var,
                    "phoenix",
                    &[("host", host), ("port", port_arg(c))],
                    &[],
                    &[],
                ),
            ),
            "tdengine" => {
                let user = sec.user();
                let pw = sec.password();
                sa(
                    vec!["taospy"],
                    sa_engine(
                        var,
                        "taosrest",
                        &[
                            ("username", user),
                            ("password", Some(pw)),
                            ("host", host),
                            ("port", port_arg(c)),
                            ("database", db),
                        ],
                        &[],
                        &[],
                    ),
                )
            }
            _ => Setup::none(format!(
                "DBine has no Python mapping for this engine ({id}) yet"
            )),
        },
    }
}

/// pyodbc with the driver's ODBC driver name (or the DSN).
/// LanceDB: a folder, a bucket, or LanceDB Cloud / Enterprise (`db://`).
fn lance_setup(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let mut st = Setup {
        packages: vec!["lancedb", "duckdb"],
        imports: vec!["import os", "import duckdb", "import lancedb"],
        helpers: vec![LANCEDB_HELPER],
        ..Setup::new(Kind::Lance)
    };
    let uri = c.host.trim();
    let scheme = uri.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        Some("db") => {
            let key = sec.get("API_KEY", "the LanceDB Cloud or Enterprise API key", true);
            let mut args = vec![
                py_lit(uri),
                format!("api_key={key}"),
                format!("region={}", py_lit(c.opt("region").unwrap_or("us-east-1"))),
            ];
            if let Some(h) = c.opt("host_override") {
                args.push(format!("host_override={}", py_lit(h)));
            }
            st.code
                .push(format!("{var} = lancedb.connect({})", args.join(", ")));
            st.notes.push(format!("«{}» is LanceDB Cloud or Enterprise: DuckDB reads each table a cell names whole (to_arrow); a vector search uses LanceDB's own search.", c.name));
        }
        Some(s) if s != "file" => {
            st.code
                .push(format!("{var} = lancedb.connect({})", py_lit(uri)));
            st.notes.push(format!("«{}» keeps its storage options (the bucket's credentials) with DBine's secrets: set them for Python, as the cloud's environment variables (AWS_ACCESS_KEY_ID…) or `storage_options=` in `lancedb.connect`.", c.name));
        }
        _ => {
            let path = if uri.starts_with("~/") {
                format!("os.path.expanduser({})", py_lit(uri))
            } else {
                py_lit(uri)
            };
            st.code.push(format!("{var} = lancedb.connect({path})"));
        }
    }
    st
}

/// A folder of Faiss indexes (or one index file): the path, which the
/// cells' `faiss_frame` opens with `faiss.read_index`.
fn faiss_setup(c: &PyConn, var: &str) -> Setup {
    let mut st = Setup {
        packages: vec!["faiss-cpu", "numpy"],
        imports: vec![
            "import os",
            "import json",
            "import numpy as np",
            "import faiss",
        ],
        helpers: vec![FAISS_HELPER],
        ..Setup::new(Kind::Faiss)
    };
    let path = c.host.trim();
    let path = if path.starts_with("~/") {
        format!("os.path.expanduser({})", py_lit(path))
    } else {
        py_lit(path)
    };
    st.code.push(format!(
        "{var} = {path}  # a folder of Faiss indexes, or one index file"
    ));
    st
}

/// The console's commands that only read (crates/drivers/faiss/src/console.rs).
const FAISS_READS: &[&str] = &[
    "search",
    "range_search",
    "reconstruct",
    "reconstruct_n",
    "info",
];
const FAISS_WRITES: &[&str] = &[
    "add",
    "add_with_ids",
    "update",
    "remove_ids",
    "drop_field",
    "train",
    "create",
    "set",
    "rename",
    "drop",
    "backup",
    "restore",
    "delete_backup",
];

/// A Faiss console cell (`search docs {"vector": […], "k": 5}`) as Python:
/// one reading command through `faiss_frame`.
fn faiss_cell(client: &str, source: &str) -> Result<String, String> {
    let text: String = source
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with('#') || t.starts_with("//"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    let verb: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase();
    let rest = text[verb.len()..].trim_start();
    if FAISS_WRITES.contains(&verb.as_str()) {
        return Err(format!(
            "`{verb}` changes the index: it isn't run from the exported notebook"
        ));
    }
    if verb == "list" {
        return Ok(format!(
            "pd.DataFrame({{\"name\": sorted(os.path.splitext(f)[0] for f in os.listdir({client}) if f.endswith((\".faiss\", \".index\")))}})"
        ));
    }
    if !FAISS_READS.contains(&verb.as_str()) {
        return Err(format!("`{verb}` isn't a command of DBine's Faiss console"));
    }
    let (name, body) = match rest.strip_prefix('"') {
        Some(q) => {
            let end = q.find('"').ok_or("the index name has no closing quote")?;
            (q[..end].to_string(), q[end + 1..].trim())
        }
        None => {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '{')
                .unwrap_or(rest.len());
            (rest[..end].to_string(), rest[end..].trim())
        }
    };
    if name.is_empty() {
        return Err(format!("`{verb}` needs the index's name"));
    }
    let body: Value = if body.is_empty() {
        Value::Object(Default::default())
    } else {
        serde_json::from_str(body).map_err(|_| {
            "the cell holds more than one command, or its JSON body doesn't parse: a cell runs one command in the exported notebook".to_string()
        })?
    };
    if body.get("exact").and_then(Value::as_bool) == Some(true) {
        return Err("`exact` is DBine's scan of every stored vector: in Python, set nprobe to the index's nlist (IVF), or search an IndexFlat of the vectors reconstruct_n gives".into());
    }
    Ok(format!(
        "faiss_frame({client}, {}, {}, {})",
        py_lit(&verb),
        py_lit(&name),
        py_value(&body)
    ))
}

/// The connection's namespace (its database), as LanceDB's path.
fn lance_ns(c: &PyConn) -> Vec<String> {
    let d = c.database.trim();
    if d.is_empty() || d == "default" {
        Vec::new()
    } else {
        d.split('/').map(str::to_string).collect()
    }
}

fn py_list(items: &[String]) -> String {
    let lits: Vec<String> = items.iter().map(|s| py_lit(s)).collect();
    format!("[{}]", lits.join(", "))
}

/// Where `kw` (lower case, one word) starts in `s` at depth 0, outside
/// quotes, as a whole word, from byte `from`.
fn top_kw(s: &str, kw: &str, from: usize) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let b = s.as_bytes();
    let (mut depth, mut quote) = (0i32, None::<u8>);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                b'\'' | b'"' => quote = Some(c),
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                _ if depth == 0
                    && i >= from
                    && lower[i..].starts_with(kw)
                    && (i == 0 || !word(b[i - 1]))
                    && b.get(i + kw.len()).is_none_or(|n| !word(*n)) =>
                {
                    return Some(i)
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// A name as the console takes it, bare or in double quotes, and the rest.
fn lance_name(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut it = rest.char_indices().peekable();
        while let Some((i, ch)) = it.next() {
            if ch == '"' {
                if matches!(it.peek(), Some((_, '"'))) {
                    out.push('"');
                    it.next();
                    continue;
                }
                return Some((out, &rest[i + 1..]));
            }
            out.push(ch);
        }
        return None;
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$')))
        .unwrap_or(s.len());
    (end > 0).then(|| (s[..end].to_string(), &s[end..]))
}

/// `kw` (lower case) at the start of `s`, as a whole word: the rest.
fn strip_kw<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let s = s.trim_start();
    let head = s.get(..kw.len())?;
    let rest = &s[kw.len()..];
    (head.eq_ignore_ascii_case(kw)
        && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(rest)
}

/// The console's vector search, `SELECT <columns> FROM <table> [WHERE …]
/// ORDER BY distance(<column>, [<vector>] [, '<options>']) [ASC] LIMIT k
/// [OFFSET n]`, as LanceDB's search in Python; `None` when the query isn't
/// one.
fn lance_search(sql: &str, client: &str, ns: &[String]) -> Option<String> {
    let rest = strip_kw(sql, "select")?;
    let from = top_kw(rest, "from", 0)?;
    let cols = rest[..from].trim();
    let (table, mut rest) = lance_name(&rest[from + 4..])?;
    let mut filter = None;
    if let Some(after) = strip_kw(rest, "where") {
        let order = top_kw(after, "order", 0)?;
        filter = Some(after[..order].trim().to_string());
        rest = &after[order..];
    }
    let rest = strip_kw(strip_kw(rest, "order")?, "by")?;
    let rest = strip_kw(rest, "distance")?.trim_start().strip_prefix('(')?;
    let close = {
        let (mut depth, mut quote) = (1i32, None::<char>);
        let mut at = None;
        for (i, ch) in rest.char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None => match ch {
                    '\'' | '"' => quote = Some(ch),
                    '(' | '[' => depth += 1,
                    ')' | ']' => {
                        depth -= 1;
                        if depth == 0 {
                            at = Some(i);
                            break;
                        }
                    }
                    _ => {}
                },
            }
        }
        at?
    };
    let args = &rest[..close];
    let mut rest = &rest[close + 1..];
    let (column, after) = lance_name(args)?;
    let after = after.trim_start().strip_prefix(',')?.trim_start();
    let inner = after.strip_prefix('[')?;
    let end = inner.find(']')?;
    let items: Vec<&str> = inner[..end].split(',').map(str::trim).collect();
    if items.is_empty() || items.iter().any(|x| x.parse::<f64>().is_err()) {
        return None;
    }
    let vector = items.join(", ");
    let after = inner[end + 1..].trim_start();
    let opts = match after.strip_prefix(',') {
        Some(o) => {
            let o = o.trim();
            let text = o.strip_prefix('\'')?.strip_suffix('\'')?;
            if text.contains('\'') {
                return None;
            }
            Some(text.to_string())
        }
        None if after.is_empty() => None,
        None => return None,
    };
    if let Some(r) = strip_kw(rest, "asc") {
        rest = r;
    }
    let rest_limit = strip_kw(rest, "limit")?.trim_start();
    let digits = rest_limit
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest_limit.len());
    let limit: u64 = rest_limit[..digits].parse().ok()?;
    let mut rest = &rest_limit[digits..];
    let mut offset = None;
    if let Some(o) = strip_kw(rest, "offset") {
        let o = o.trim_start();
        let d = o.find(|c: char| !c.is_ascii_digit()).unwrap_or(o.len());
        offset = Some(o[..d].parse::<u64>().ok()?);
        rest = &o[d..];
    }
    if !rest.trim().is_empty() {
        return None;
    }
    let mut metric = "l2".to_string();
    let mut tail = String::new();
    let mut bypass = false;
    for part in opts
        .iter()
        .flat_map(|o| o.split(','))
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let (k, v) = part.split_once('=')?;
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "metric"
                if ["l2", "cosine", "dot", "hamming"]
                    .contains(&v.to_ascii_lowercase().as_str()) =>
            {
                metric = v.to_ascii_lowercase()
            }
            "nprobes" | "refine_factor" | "ef" => {
                let n: u64 = v.parse().ok()?;
                tail.push_str(&format!(".{k}({n})"));
            }
            "use_index" if v.eq_ignore_ascii_case("false") => bypass = true,
            "use_index" if v.eq_ignore_ascii_case("true") => {}
            _ => return None,
        }
    }
    let columns: Option<Vec<String>> = if cols == "*" {
        None
    } else {
        let mut names = Vec::new();
        for part in cols.split(',') {
            let (n, r) = lance_name(part)?;
            if !r.trim().is_empty() {
                return None;
            }
            names.push(n);
        }
        Some(names)
    };
    let ns_arg = if ns.is_empty() {
        String::new()
    } else {
        format!(", namespace_path={}", py_list(ns))
    };
    let mut code = format!(
        "{client}.open_table({}{ns_arg}).search([{vector}], vector_column_name={}).distance_type({})",
        py_lit(&table),
        py_lit(&column),
        py_lit(&metric)
    );
    if let Some(f) = filter {
        code.push_str(&format!(".where({}, prefilter=True)", py_lit(&f)));
    }
    code.push_str(&tail);
    if bypass {
        code.push_str(".bypass_vector_index()");
    }
    code.push_str(&format!(".limit({limit})"));
    if let Some(o) = offset {
        code.push_str(&format!(".offset({o})"));
    }
    code.push_str(".to_pandas()");
    if let Some(names) = columns {
        code.push_str(&format!("[{}]", py_list(&names)));
    }
    Some(code)
}

/// `name(` in `lower`, as a call.
fn calls(lower: &str, name: &str) -> bool {
    lower.match_indices(name).any(|(i, _)| {
        let before = lower[..i].chars().next_back();
        let after = lower[i + name.len()..].trim_start();
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') && after.starts_with('(')
    })
}

/// A LanceDB console read as Python: LanceDB's search for a vector search,
/// DuckDB over the tables for the rest. What writes, or needs the
/// console's own functions, says why it isn't exported.
fn lance_query(client: &str, c: &PyConn, source: &str) -> Result<String, String> {
    let sql = source.trim().trim_end_matches(';').trim_end();
    let first: String = sql
        .trim_start_matches(|ch: char| ch == '(' || ch.is_whitespace())
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
        .collect::<String>()
        .to_ascii_uppercase();
    match first.as_str() {
        "SELECT" | "WITH" | "VALUES" | "SHOW" | "DESCRIBE" | "DESC" => {}
        "EXPLAIN" => {
            return Err(
                "plans are DataFusion's, from LanceDB's console: see them with «Explicar» in DBine"
                    .into(),
            )
        }
        _ => {
            let head: Vec<&str> = sql.split_whitespace().take(3).collect();
            return Err(format!(
                "`{}…` changes data or structure: it isn't run from the exported notebook",
                head.join(" ")
            ));
        }
    }
    // Read as LanceDB's driver reads it; the engine-blind reading only if
    // this build doesn't have it.
    let write = match dbine_drivers::find("lancedb") {
        Some(d) => dbine_driver::read_only::first_write_for_driver(d.as_ref(), sql),
        None => dbine_driver::read_only::first_write(sql),
    };
    if let Some(w) = write {
        return Err(format!(
            "`{w}` changes data or structure: it isn't run from the exported notebook"
        ));
    }
    let ns = lance_ns(c);
    if let Some(code) = lance_search(sql, client, &ns) {
        return Ok(code);
    }
    let lower = sql.to_ascii_lowercase();
    if calls(&lower, "fts") {
        return Err("`fts()` is LanceDB's console's: in Python, `table.search(\"<terms>\", query_type=\"fts\", fts_columns=\"<column>\").to_pandas()`".into());
    }
    for f in [
        "distance",
        "exact_distance",
        "cosine_distance",
        "inner_product",
    ] {
        if calls(&lower, f) {
            return Err(format!("`{f}()` is LanceDB's console's, outside `ORDER BY distance(…) LIMIT k`: in Python, `table.search([…], vector_column_name=\"<column>\")`, or DuckDB's `array_distance` / `array_cosine_distance`"));
        }
    }
    let ns_arg = if ns.is_empty() {
        String::new()
    } else {
        format!(", namespace={}", py_list(&ns))
    };
    Ok(format!(
        "lancedb_frame({client}, {}{ns_arg})",
        py_block(sql)
    ))
}

fn odbc_setup(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let mut parts: Vec<String> = Vec::new();
    match (c.driver.as_str(), c.opt("dsn"), c.opt("odbc_driver")) {
        ("odbc", Some(dsn), _) => parts.push(format!("DSN={}", odbc_value(dsn))),
        ("odbc", None, _) => return Setup::none("this ODBC connection uses a connection string, which DBine keeps with the secrets (it may hold credentials): write it in pyodbc.connect"),
        (_, _, Some(d)) => parts.push(format!("DRIVER={{{}}}", d.replace('}', "}}"))),
        _ => return Setup::none("the connection names no ODBC driver: write the connection string in pyodbc.connect"),
    }
    let file = matches!(c.driver.as_str(), "access" | "dbase");
    if file {
        parts.push(format!("DBQ={}", odbc_value(&c.database)));
    } else {
        if !c.host.is_empty() {
            parts.push(format!("SERVER={}", odbc_value(&c.host)));
        }
        if c.port() != 0 {
            parts.push(format!("PORT={}", c.port()));
        }
        if !c.database.is_empty() {
            parts.push(format!("DATABASE={}", odbc_value(&c.database)));
        }
    }
    let mut st = Setup {
        packages: vec!["pyodbc"],
        imports: vec!["import os", "import warnings", "import pyodbc"],
        ..Setup::new(Kind::Dbapi)
    };
    let user = sec.user();
    if let Some(u) = &user {
        // A literal user goes in the string; one from a variable is added to it.
        if u.starts_with('"') {
            parts.push(format!("UID={}", odbc_value(&c.username)));
        }
    }
    let mut expr = py_lit(&(parts.join(";") + ";"));
    if let Some(u) = user.filter(|u| !u.starts_with('"')) {
        expr.push_str(&format!(" + \"UID=\" + {u} + \";\""));
    }
    let pw = sec.password();
    expr.push_str(&format!(" + \"PWD=\" + ({pw} or \"\") + \";\""));
    st.code.push(format!("{var} = pyodbc.connect({expr})"));
    st.code.push(
        "warnings.filterwarnings(\"ignore\", message=\".*pandas only supports SQLAlchemy.*\")"
            .into(),
    );
    st
}

// ---------------------------------------------------------------------------
// Ahnlich: its command language (crates/drivers/ahnlich/src/dsl.rs) read
// into ahnlich-client-py's requests. Only reads, the driver's read-only
// allowlist; a cell with any other command is commented.

/// The commands a read-only Ahnlich connection runs
/// (crates/drivers/ahnlich/src/readonly.rs, `READS`).
const AHNLICH_READS: &[&str] = &[
    "PING",
    "INFOSERVER",
    "LISTCLIENTS",
    "LISTSTORES",
    "LISTSTOREENTRIES",
    "GETSTORE",
    "GETKEY",
    "GETPRED",
    "GETSIMN",
];

/// Ahnlich's other commands: they write, so the export refuses them.
const AHNLICH_WRITES: &[&str] = &[
    "CREATESTORE",
    "DROPSTORE",
    "CLEARSTORE",
    "DROPSCHEMA",
    "SET",
    "UPSERT",
    "DELKEY",
    "DELPRED",
    "CREATEPREDINDEX",
    "DROPPREDINDEX",
    "CREATENONLINEARALGORITHMINDEX",
    "DROPNONLINEARALGORITHMINDEX",
    "PURGESTORES",
];

/// The DB service's client: grpclib's channel (TLS verified, with the
/// connection's CA file when it has one) and, when the server asks for
/// authentication, the `Bearer user:key` header on every call, the key from
/// the environment.
fn ahnlich_setup(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let ai = c.driver == "ahnlich-ai";
    let mut st = Setup {
        packages: vec!["ahnlich-client-py"],
        imports: vec![
            "import os",
            "import betterproto",
            "import numpy as np",
            "from grpclib.client import Channel",
            "from ahnlich_client_py.grpc import keyval as ahnlich_keyval, metadata as ahnlich_metadata, predicates as ahnlich_predicates",
            "from ahnlich_client_py.grpc.algorithm import algorithms as ahnlich_algorithms",
        ],
        helpers: vec![AHNLICH_HELPER],
        ..Setup::new(if ai { Kind::AhnlichAi } else { Kind::Ahnlich })
    };
    st.imports.extend(if ai {
        [
            "from ahnlich_client_py.grpc.ai import preprocess as ahnlich_preprocess, query as ahnlich_ai_query",
            "from ahnlich_client_py.grpc.services.ai_service import AiServiceStub",
        ]
    } else {
        [
            "from ahnlich_client_py.grpc.db import query as ahnlich_query",
            "from ahnlich_client_py.grpc.services.db_service import DbServiceStub",
        ]
    });
    let host = if c.host.is_empty() {
        "localhost"
    } else {
        c.host.as_str()
    };
    let mut channel = vec![
        format!("host={}", py_lit(host)),
        format!("port={}", c.port()),
    ];
    if c.encrypt {
        channel.push(
            match c.tls.ca_file.as_deref().filter(|f| !f.trim().is_empty()) {
                Some(ca) => {
                    st.imports.push("import ssl");
                    format!("ssl=ssl.create_default_context(cafile={})", py_lit(ca))
                }
                None => "ssl=True".into(),
            },
        );
    }
    let auth = sec.user().map(|user| {
        format!(
            ", metadata={{\"authorization\": \"Bearer \" + {user} + \":\" + {}}}",
            sec.password()
        )
    });
    st.code.push(format!(
        "{var} = {}(Channel({}){})",
        if ai { "AiServiceStub" } else { "DbServiceStub" },
        channel.join(", "),
        auth.unwrap_or_default()
    ));
    st.notes.push(format!(
        "«{}»'s cells use `await` (ahnlich-client-py is asynchronous): run them in Jupyter or IPython.",
        c.name
    ));
    st
}

/// A cell of Ahnlich commands as Python: each read awaited in order, the
/// last one's answer as the DataFrame `var`.
fn ahnlich_cell(source: &str, client: &str, var: &str, ai: bool) -> Result<String, String> {
    let statements = ahnlich_statements(source);
    if statements.is_empty() {
        return Err("the cell has no command to run".into());
    }
    let mut calls = Vec::new();
    for text in &statements {
        let mut p = AhnlichParser::new(text);
        p.ai = ai;
        calls.push(p.call(client)?);
    }
    let last = calls.pop().unwrap_or_default();
    calls.push(format!("{var} = ahnlich_frame({last})"));
    Ok(calls.join("\n"))
}

/// The statements of `source`, as the driver splits them: each ends at `;`
/// or at the end of its line, unless a parenthesis, bracket or brace is
/// still open; a line starting with `#` is a comment.
fn ahnlich_statements(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut line_blank = true;
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
            continue;
        }
        match c {
            '#' if line_blank => {
                while chars.peek().is_some_and(|n| *n != '\n') {
                    chars.next();
                }
                continue;
            }
            '\n' => {
                line_blank = true;
                if depth == 0 {
                    out.push(std::mem::take(&mut cur));
                } else {
                    cur.push(' ');
                }
                continue;
            }
            ';' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '"' => quoted = true,
            _ => {}
        }
        if !c.is_whitespace() {
            line_blank = false;
        }
        cur.push(c);
    }
    out.push(cur);
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// One Ahnlich command read into ahnlich-client-py's request (the same
/// grammar as crates/drivers/ahnlich/src/dsl.rs, for the reads).
struct AhnlichParser<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    /// The AI proxy's language: keys are inputs (`[text]`), not vectors.
    ai: bool,
}

type Ar<T> = Result<T, String>;

fn ahnlich_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

impl<'a> AhnlichParser<'a> {
    fn new(s: &'a str) -> Self {
        AhnlichParser {
            s,
            b: s.as_bytes(),
            i: 0,
            ai: false,
        }
    }

    fn err(&self, what: &str) -> String {
        format!("`{}` isn't Ahnlich's syntax: {what}", self.s.trim())
    }

    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8, what: &str) -> Ar<()> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(self.err(&format!("expected {what}")))
        }
    }

    fn kw(&mut self, kw: &str) -> bool {
        self.ws();
        let end = self.i + kw.len();
        if end <= self.b.len()
            && self.s.is_char_boundary(end)
            && self.s[self.i..end].eq_ignore_ascii_case(kw)
            && !self.b.get(end).copied().is_some_and(ahnlich_word_byte)
        {
            self.i = end;
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Ar<()> {
        if self.kw(kw) {
            Ok(())
        } else {
            Err(self.err(&format!("expected {}", kw.to_ascii_uppercase())))
        }
    }

    fn word(&mut self) -> Option<&'a str> {
        self.ws();
        let start = self.i;
        while self.i < self.b.len() && ahnlich_word_byte(self.b[self.i]) {
            self.i += 1;
        }
        (self.i > start).then(|| &self.s[start..self.i])
    }

    fn quoted(&mut self) -> Ar<Option<String>> {
        if self.peek() != Some(b'"') {
            return Ok(None);
        }
        let start = self.i;
        let mut j = self.i + 1;
        while j < self.b.len() && self.b[j] != b'"' {
            if self.b[j] == b'\\' {
                j += 1;
            }
            j += 1;
        }
        if j >= self.b.len() {
            return Err(self.err("a quote isn't closed"));
        }
        let v: String = serde_json::from_str(&self.s[start..=j])
            .map_err(|e| self.err(&format!("a quoted text isn't valid ({e})")))?;
        self.i = j + 1;
        Ok(Some(v))
    }

    fn name(&mut self, what: &str) -> Ar<String> {
        if let Some(q) = self.quoted()? {
            return Ok(q);
        }
        self.word()
            .map(str::to_string)
            .ok_or_else(|| self.err(&format!("expected {what}")))
    }

    fn uint(&mut self, what: &str) -> Ar<u64> {
        self.ws();
        let start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        self.s[start..self.i]
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| self.err(&format!("{what} is a whole number above zero")))
    }

    /// `[0.1, -2, 3e-2]` as a Python list of floats.
    fn vector(&mut self) -> Ar<String> {
        self.expect(b'[', "a vector such as [0.1, 0.2]")?;
        if self.eat(b']') {
            return Err(self.err("a vector can't be empty"));
        }
        let mut nums = Vec::new();
        loop {
            self.ws();
            let start = self.i;
            while self.i < self.b.len()
                && (self.b[self.i].is_ascii_digit() || b"+-.eE".contains(&self.b[self.i]))
            {
                self.i += 1;
            }
            let text = &self.s[start..self.i];
            let n: f32 = text
                .parse()
                .ok()
                .filter(|n: &f32| n.is_finite())
                .ok_or_else(|| self.err(&format!("`{text}` isn't a 32-bit number")))?;
            nums.push(py_float(f64::from(n), text));
            if self.eat(b']') {
                break;
            }
            self.expect(b',', "`,` or `]`")?;
        }
        Ok(format!(
            "ahnlich_keyval.StoreKey(key=[{}])",
            nums.join(", ")
        ))
    }

    /// A value: quoted text, an image (`/x…`) or audio (`/a…`) in hex, or
    /// the raw text up to the next delimiter.
    fn value(&mut self) -> Ar<String> {
        let mv = |field: &str, v: String| format!("ahnlich_metadata.MetadataValue({field}={v})");
        if let Some(q) = self.quoted()? {
            return Ok(mv("raw_string", py_lit(&q)));
        }
        self.ws();
        let start = self.i;
        while self.i < self.b.len() && !b",[()]}\n\r".contains(&self.b[self.i]) {
            self.i += 1;
        }
        let raw = self.s[start..self.i].trim_end();
        self.i = start + raw.len();
        if raw.is_empty() {
            return Err(self.err("a value is missing"));
        }
        for (prefix, field) in [("/x", "image"), ("/a", "audio")] {
            if let Some(hex) = raw.strip_prefix(prefix) {
                if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(self.err(&format!("`{raw}` isn't hexadecimal")));
                }
                return Ok(mv(
                    field,
                    format!("bytes.fromhex({})", py_lit(&hex.to_ascii_lowercase())),
                ));
            }
        }
        Ok(mv("raw_string", py_lit(raw)))
    }

    fn values(&mut self) -> Ar<String> {
        self.expect(b'(', "a list of values in parentheses")?;
        let mut out = vec![self.value()?];
        while self.eat(b',') {
            out.push(self.value()?);
        }
        self.expect(b')', "`)`")?;
        Ok(format!("[{}]", out.join(", ")))
    }

    fn condition(&mut self) -> Ar<String> {
        self.expect(b'(', "a condition in parentheses, such as (author = ana)")?;
        let c = self.expression()?;
        self.expect(b')', "`)` at the end of the condition")?;
        Ok(c)
    }

    /// One comparison, or `(expression)` followed by `AND`/`OR` and the rest.
    fn expression(&mut self) -> Ar<String> {
        if self.peek() != Some(b'(') {
            return self.comparison();
        }
        self.i += 1;
        let mut out = self.expression()?;
        self.expect(b')', "`)`")?;
        loop {
            let (field, class) = if self.kw("and") {
                ("and_", "AndCondition")
            } else if self.kw("or") {
                ("or_", "OrCondition")
            } else {
                return Ok(out);
            };
            let right = self.expression()?;
            out = format!("ahnlich_predicates.PredicateCondition({field}=ahnlich_predicates.{class}(left={out}, right={right}))");
        }
    }

    fn comparison(&mut self) -> Ar<String> {
        let key = py_lit(&self.name("the condition's key")?);
        let (field, class, arg) = if self.kw("not") {
            self.expect_kw("in")?;
            ("not_in", "NotIn", format!("values={}", self.values()?))
        } else if self.kw("in") {
            ("in_", "In", format!("values={}", self.values()?))
        } else if self.peek() == Some(b'!') && self.b.get(self.i + 1) == Some(&b'=') {
            self.i += 2;
            (
                "not_equals",
                "NotEquals",
                format!("value={}", self.value()?),
            )
        } else if self.eat(b'=') {
            ("equals", "Equals", format!("value={}", self.value()?))
        } else {
            return Err(self.err("a condition compares with =, !=, IN or NOT IN"));
        };
        Ok(format!("ahnlich_predicates.PredicateCondition(value=ahnlich_predicates.Predicate({field}=ahnlich_predicates.{class}(key={key}, {arg})))"))
    }

    /// `SCHEMA name` when it comes now.
    fn schema(&mut self, args: &mut Vec<String>) -> Ar<()> {
        if self.kw("schema") {
            let s = self.name("the schema's name")?;
            args.push(format!("schema={}", py_lit(&s)));
        }
        Ok(())
    }

    /// `IN store`, and `SCHEMA name` when it follows.
    fn in_store(&mut self, args: &mut Vec<String>) -> Ar<()> {
        self.expect_kw("in")?;
        let store = self.name("the store's name")?;
        args.insert(0, format!("store={}", py_lit(&store)));
        self.schema(args)
    }

    /// The whole command as its awaited call on `client`.
    fn call(&mut self, client: &str) -> Ar<String> {
        let at = self.i;
        let Some(word) = self.word().map(str::to_ascii_uppercase) else {
            return Err(self.err("no command"));
        };
        if AHNLICH_WRITES.contains(&word.as_str()) {
            return Err(format!(
                "`{}` changes data or settings: it isn't run from the exported notebook",
                self.s.trim()
            ));
        }
        if !AHNLICH_READS.contains(&word.as_str()) {
            self.i = at;
            return Err(format!(
                "`{}` isn't one of Ahnlich's commands",
                self.s.trim()
            ));
        }
        let mut args: Vec<String> = Vec::new();
        let (method, request) = match word.as_str() {
            "PING" => ("ping", "Ping"),
            "INFOSERVER" => ("info_server", "InfoServer"),
            "LISTCLIENTS" => ("list_clients", "ListClients"),
            "LISTSTORES" => {
                self.schema(&mut args)?;
                ("list_stores", "ListStores")
            }
            "GETSTORE" => {
                let store = self.name("the store's name")?;
                args.push(format!("store={}", py_lit(&store)));
                self.schema(&mut args)?;
                ("get_store", "GetStore")
            }
            "LISTSTOREENTRIES" => {
                let store = self.name("the store's name")?;
                args.push(format!("store={}", py_lit(&store)));
                let (mut limit, mut cursor, mut cond, mut schema) = (None, None, None, None);
                loop {
                    if limit.is_none() && self.kw("limit") {
                        limit = Some(format!("limit={}", self.uint("the limit")?));
                    } else if cursor.is_none() && self.kw("cursor") {
                        let c = self.word().unwrap_or_default();
                        if c.is_empty() || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return Err(
                                self.err("the cursor is the hexadecimal number of the page before")
                            );
                        }
                        cursor = Some(format!("cursor={}", py_lit(c)));
                    } else if cond.is_none() && self.kw("where") {
                        cond = Some(format!("condition={}", self.condition()?));
                    } else if schema.is_none() && self.kw("schema") {
                        schema = Some(format!(
                            "schema={}",
                            py_lit(&self.name("the schema's name")?)
                        ));
                    } else {
                        break;
                    }
                }
                args.extend([limit, cursor, cond, schema].into_iter().flatten());
                ("list_store_entries", "ListStoreEntries")
            }
            "GETKEY" => {
                self.expect(b'(', "the keys in parentheses, such as ([0.1, 0.2])")?;
                let mut keys = vec![self.key()?];
                while self.eat(b',') {
                    keys.push(self.key()?);
                }
                self.expect(b')', "`)`")?;
                args.push(format!("keys=[{}]", keys.join(", ")));
                self.in_store(&mut args)?;
                ("get_key", "GetKey")
            }
            "GETPRED" => {
                args.push(format!("condition={}", self.condition()?));
                self.in_store(&mut args)?;
                ("get_pred", "GetPred")
            }
            "GETSIMN" => {
                let n = self.uint("how many entries to return")?;
                self.expect_kw("with")?;
                let input = self.key()?;
                self.expect_kw("using")?;
                let algorithm = match self.word().map(str::to_ascii_lowercase).as_deref() {
                    Some("cosinesimilarity") => "CosineSimilarity",
                    Some("euclideandistance") => "EuclideanDistance",
                    Some("dotproductsimilarity") => "DotProductSimilarity",
                    Some("kdtree") => "KDTree",
                    Some("hnsw") => "HNSW",
                    _ => return Err(self.err("the algorithm is cosinesimilarity, euclideandistance, dotproductsimilarity, kdtree or hnsw")),
                };
                // The AI proxy's preprocessing, before the store.
                let preprocess = if self.ai {
                    let action =
                        if self.kw("preprocessaction") {
                            match self.word().map(str::to_ascii_lowercase).as_deref() {
                                Some("nopreprocessing") => "NoPreprocessing",
                                Some("modelpreprocessing") => "ModelPreprocessing",
                                _ => return Err(self.err(
                                    "the preprocessing is nopreprocessing or modelpreprocessing",
                                )),
                            }
                        } else {
                            "ModelPreprocessing"
                        };
                    Some(format!(
                        "preprocess_action=ahnlich_preprocess.PreprocessAction.{action}"
                    ))
                } else {
                    None
                };
                let mut rest = Vec::new();
                self.in_store(&mut rest)?;
                let store = rest.remove(0);
                args.push(store);
                args.push(format!("search_input={input}"));
                args.push(format!("closest_n={n}"));
                args.push(format!(
                    "algorithm=ahnlich_algorithms.Algorithm.{algorithm}"
                ));
                args.extend(preprocess);
                if self.kw("where") {
                    args.push(format!("condition={}", self.condition()?));
                }
                // SCHEMA before or after the condition.
                if rest.is_empty() {
                    self.schema(&mut rest)?;
                }
                args.extend(rest);
                ("get_sim_n", "GetSimN")
            }
            _ => unreachable!("every read is above"),
        };
        if self.peek().is_some() {
            return Err(self.err(&format!("unexpected `{}`", &self.s[self.i..])));
        }
        let module = if self.ai {
            "ahnlich_ai_query"
        } else {
            "ahnlich_query"
        };
        Ok(format!(
            "await {client}.{method}({module}.{request}({}))",
            args.join(", ")
        ))
    }

    /// A key: a vector, or on the AI proxy an input (`[text]`, `[/x…]`).
    fn key(&mut self) -> Ar<String> {
        if !self.ai {
            return self.vector();
        }
        self.expect(b'[', "the input in brackets, such as [a text]")?;
        let v = self.value()?;
        self.expect(b']', "`]`")?;
        Ok(v.replace(
            "ahnlich_metadata.MetadataValue(",
            "ahnlich_keyval.StoreInput(",
        ))
    }
}

/// A float32 of a vector as Python writes it: the shortest text that reads
/// back as the same float32 (`0.1`, not `0.10000000149011612`), with a dot.
fn py_float(f: f64, typed: &str) -> String {
    let short = format!("{}", f as f32);
    let text = if short.parse::<f32>().ok() == Some(f as f32) {
        short
    } else {
        typed.to_string()
    };
    if text.contains(['.', 'e', 'E', 'n', 'i']) {
        text
    } else {
        format!("{text}.0")
    }
}

/// Ahnlich's answers as the driver shows them (crates/drivers/ahnlich/src/rows.rs):
/// one row per entry (`key`, `similarity` when ranked, its values; a value
/// named `key` or `similarity` as `metadata.<name>`, bytes as `0x…` hex),
/// per store, per client, or the server's.
const AHNLICH_HELPER: &str = r##"def ahnlich_value(v):
    """A value of an entry as DBine shows it: its text, or its bytes as 0x… hex."""
    kind, x = betterproto.which_one_of(v, "value")
    if kind in ("image", "audio"):
        return "0x" + x.hex().upper()
    return x


def ahnlich_key(k):
    """An entry's key: a vector's numbers, or the input an AI store's model embedded (text, or bytes as 0x… hex)."""
    if hasattr(k, "key"):
        return np.asarray(k.key, dtype=np.float32)
    return ahnlich_value(k) if betterproto.which_one_of(k, "value")[0] else None


def ahnlich_store(s):
    """A store's facts, one row (an AI store's with its models and the DB's facts behind it)."""
    ai = hasattr(s, "query_model")
    db = s.db_info if ai else s
    row = {"name": s.name}
    if ai:
        row["query_model"] = getattr(s.query_model, "name", s.query_model)
        row["index_model"] = getattr(s.index_model, "name", s.index_model)
    row.update({
        "len": db.len, "size_in_bytes": db.size_in_bytes, "dimension": s.dimension,
        "predicate_indices": ", ".join(s.predicate_indices),
        "non_linear_indices": ", ".join(betterproto.which_one_of(i, "index")[0] for i in db.non_linear_indices),
    })
    return row


def ahnlich_frame(reply):
    """An Ahnlich answer as a DataFrame: entries (key, similarity, values), stores, clients or the server."""
    if hasattr(reply, "entries"):
        rows = []
        for e in reply.entries:
            row = {"key": ahnlich_key(e.key)}
            if hasattr(e, "similarity"):
                row["similarity"] = e.similarity.value
            for k, v in e.value.value.items():
                row["metadata." + k if k in ("key", "similarity") else k] = ahnlich_value(v)
            rows.append(row)
        return pd.DataFrame(rows)
    if hasattr(reply, "stores"):
        return pd.DataFrame([ahnlich_store(s) for s in reply.stores])
    if hasattr(reply, "dimension"):
        return pd.DataFrame([ahnlich_store(reply)])
    if hasattr(reply, "clients"):
        return pd.DataFrame([{"address": c.address, "time_connected": c.time_connected} for c in reply.clients])
    if hasattr(reply, "info"):
        i = reply.info
        kind = getattr(i.type, "name", i.type)
        return pd.DataFrame([{"address": i.address, "version": i.version, "type": kind, "limit": i.limit, "remaining": i.remaining}])
    return pd.DataFrame([reply.to_dict()])"##;

const REDIS_HELPER: &str = r##"def redis_frame(client, script):
    """Runs each command line; the last reply as a DataFrame."""
    reply = None
    for line in script.splitlines():
        line = line.strip()
        if line and not line.startswith(("#", "//")):
            reply = client.execute_command(*shlex.split(line))
    if isinstance(reply, dict):
        return pd.DataFrame({"key": list(reply.keys()), "value": list(reply.values())})
    if isinstance(reply, (list, tuple, set)):
        return pd.DataFrame({"value": list(reply)})
    return pd.DataFrame({"value": [reply]})"##;

const HTTP_HELPER: &str = r##"def http_frame(client, method, path, body=None):
    """One HTTP request; the documents or rows of its answer as a DataFrame."""
    r = client.request(method, client.base_url + path, json=body, timeout=120)
    r.raise_for_status()
    data = r.json()
    if isinstance(data, dict):
        if isinstance(data.get("hits"), dict) and "hits" in data["hits"]:
            return pd.json_normalize([h.get("_source", h) for h in data["hits"]["hits"]])
        if "columns" in data and "rows" in data:
            return pd.DataFrame(data["rows"], columns=[c["name"] for c in data["columns"]])
        if "schema" in data and "datarows" in data:
            return pd.DataFrame(data["datarows"], columns=[c["name"] for c in data["schema"]])
        if isinstance(data.get("response"), dict) and "docs" in data["response"]:
            return pd.json_normalize(data["response"]["docs"])
        for key in ("docs", "rows"):
            if isinstance(data.get(key), list):
                return pd.json_normalize(data[key])
    return pd.json_normalize(data if isinstance(data, (dict, list)) else {"value": data})"##;

/// LanceDB SQL as DBine's console runs it (DataFusion over the tables), run
/// by DuckDB over the Lance data of the tables the query names: no access to
/// files, and a registered table is a view DuckDB only reads.
const LANCEDB_HELPER: &str = r##"def lancedb_frame(db, sql, namespace=None):
    """A LanceDB SQL read, run by DuckDB over the tables it names (read only, no files); one DataFrame."""
    con = duckdb.connect(config={"enable_external_access": False})
    ns = namespace or []
    for name in db.list_tables(namespace_path=ns).tables:
        if name.lower() in sql.lower():
            table = db.open_table(name, namespace_path=ns)
            try:
                con.register(name, table.to_lance())
            except (AttributeError, NotImplementedError):
                # LanceDB Cloud or Enterprise: the table is read whole.
                con.register(name, table.to_arrow())
    return con.sql(sql).df()"##;

/// DBine's Faiss console read in Python: the index file of a name (its
/// `.faiss` or `.index`), its fields from the `.jsonl` / `.json` beside it,
/// and each reading command as `faiss.read_index` and its method. Stored
/// vectors come in the order DBine browses them (an IVF list by list);
/// binary vectors are bits, most significant first, as `np.unpackbits`.
const FAISS_HELPER: &str = r##"def faiss_open(folder, name):
    """An index of a DBine Faiss connection (a folder of .faiss / .index files, or one file) and the fields of its .jsonl / .json beside it."""
    path = folder
    if os.path.isdir(folder):
        path = next((p for p in (os.path.join(folder, name + "." + e) for e in ("faiss", "index")) if os.path.isfile(p)), os.path.join(folder, name))
    with open(path, "rb") as f:
        binary = f.read(2) == b"IB"
    index = faiss.read_index_binary(path) if binary else faiss.read_index(path)
    fields, stem = {}, os.path.splitext(path)[0]
    if os.path.isfile(stem + ".jsonl"):
        with open(stem + ".jsonl", encoding="utf-8") as f:
            for o in (json.loads(l) for l in f if l.strip()):
                if isinstance(o, dict) and "id" in o:
                    fields[int(o.pop("id"))] = o
    elif os.path.isfile(stem + ".json"):
        with open(stem + ".json", encoding="utf-8") as f:
            d = json.load(f)
        items = d.items() if isinstance(d, dict) else [(o.pop("id", None), o) for o in d if isinstance(o, dict)]
        fields = {int(k): v for k, v in items if isinstance(v, dict) and str(k).lstrip("-").isdigit()}
    return index, binary, fields


def faiss_stored(index, binary):
    """Every stored vector with its id, in the index's order (as DBine browses it)."""
    down = faiss.downcast_IndexBinary if binary else faiss.downcast_index
    index = down(index)
    ids = None
    if hasattr(index, "id_map"):
        ids = faiss.vector_to_array(index.id_map)
        index = down(index.index)
    if hasattr(index, "invlists"):
        il, out, vecs = index.invlists, [], []
        for l in range(index.nlist):
            n = il.list_size(l)
            if n:
                lids = faiss.rev_swig_ptr(il.get_ids(l), n).copy()
                out.extend(lids.tolist())
                for o in range(n):
                    v = np.empty(index.code_size if binary else index.d, dtype="uint8" if binary else "float32")
                    index.reconstruct_from_offset(l, o, faiss.swig_ptr(v))
                    vecs.append(v)
        inner = np.array(out, dtype="int64")
        return (ids[inner] if ids is not None else inner), np.array(vecs)
    vecs = index.reconstruct_n(0, index.ntotal) if index.ntotal else np.zeros((0, index.code_size if binary else index.d))
    return (ids if ids is not None else np.arange(index.ntotal, dtype="int64")), vecs


def faiss_frame(folder, command, name, body):
    """A DBine Faiss console reading command (search, range_search, reconstruct, reconstruct_n, info) as a DataFrame: id, distance or score, vector and the fields."""
    index, binary, fields = faiss_open(folder, name)
    if command == "info":
        return pd.DataFrame({"property": ["class", "d", "ntotal", "metric_type", "is_trained"], "value": [type(faiss.downcast_IndexBinary(index) if binary else faiss.downcast_index(index)).__name__, index.d, index.ntotal, "hamming" if binary else int(index.metric_type), index.is_trained]})
    def vec(v):
        return np.unpackbits(np.asarray(v, dtype="uint8"))[: index.d].tolist() if binary else np.asarray(v, dtype="float32").tolist()
    def as_x(vs):
        return np.array([np.packbits(np.array(v, dtype="uint8")) for v in vs], dtype="uint8") if binary else np.array(vs, dtype="float32")
    ids, vectors = faiss_stored(index, binary)
    at = {int(i): p for p, i in reversed(list(enumerate(ids)))}
    def rows(found, score=None, query=None):
        out = []
        for q, i, s in found:
            r = {} if query is None else {"query": q}
            r["id"] = int(i)
            if score is not None:
                r[score] = float(s)
            if body.get("with_vector", True):
                r["vector"] = vec(vectors[at[int(i)]]) if int(i) in at else None
            r.update(fields.get(int(i), {}))
            out.append(r)
        cols = (["query"] if query is not None else []) + ["id"] + ([score] if score else []) + (["vector"] if body.get("with_vector", True) else [])
        return pd.DataFrame(out) if out else pd.DataFrame(columns=cols)
    if command == "reconstruct":
        want = body.get("ids", [body["id"]] if "id" in body else [])
        return rows([(None, i, None) for i in want if int(i) in at])
    if command == "reconstruct_n":
        start, n = int(body.get("start", 0)), int(body.get("n", 100))
        return rows([(None, i, None) for i in ids[start:start + n]])
    if "vectors" in body:
        xs = body["vectors"]
    elif "vector" in body:
        xs = [body["vector"]]
    else:
        want = body.get("ids", [body["id"]] if "id" in body else [])
        xs = [vec(vectors[at[int(i)]]) for i in want]
    x = as_x(xs)
    ps = faiss.ParameterSpace()
    if "nprobe" in body:
        ps.set_index_parameter(index, "nprobe", int(body["nprobe"]))
    if "efSearch" in body:
        ps.set_index_parameter(index, "efSearch", int(body["efSearch"]))
    score = "score" if not binary and index.metric_type in (faiss.METRIC_INNER_PRODUCT, faiss.METRIC_Jaccard) else "distance"
    many = len(xs) > 1
    if command == "range_search":
        lims, D, I = index.range_search(x, body["radius"])
        found = []
        for q in range(len(xs)):
            part = sorted(zip(D[lims[q]:lims[q + 1]], I[lims[q]:lims[q + 1]]), key=lambda t: -t[0] if score == "score" else t[0])
            if "k" in body:
                part = part[: int(body["k"])]
            found.extend((q, i, d) for d, i in part)
    else:
        D, I = index.search(x, int(body.get("k", 10)))
        found = [(q, i, d) for q in range(len(xs)) for d, i in zip(D[q], I[q]) if i >= 0]
    return rows(found, score, "query" if many else None)"##;

/// Milvus's REST API v2, as the driver reaches it: `POST` to
/// `/v2/vectordb/<endpoint>` with the database in `DB-Name` (the body's
/// `dbName`, else the connection's), signed in with the API key or token
/// from the environment, else the user and its password.
fn milvus_setup(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let mut st = Setup {
        packages: vec!["requests"],
        imports: vec!["import os", "import requests"],
        helpers: vec![MILVUS_HELPER],
        ..Setup::new(Kind::Http(Http::Milvus))
    };
    st.code.push(format!("{var} = requests.Session()"));
    st.code
        .push(format!("{var}.base_url = {}", py_lit(&http_base(c))));
    let db = if c.database.trim().is_empty() {
        "default"
    } else {
        c.database.trim()
    };
    st.code.push(format!("{var}.db_name = {}", py_lit(db)));
    let key = "the API key or a user:password token (optional)";
    st.code
        .push(format!("if {}:", sec.get("API_KEY", key, false)));
    st.code.push(format!(
        "    {var}.headers[\"Authorization\"] = \"Bearer \" + {}",
        sec.get("API_KEY", key, true)
    ));
    if let Some(u) = sec.user() {
        st.code.push("else:".into());
        st.code.push(format!(
            "    {var}.headers[\"Authorization\"] = \"Bearer \" + {u} + \":\" + {}",
            sec.password()
        ));
    }
    st
}

/// Milvus's answers as the driver shows them (crates/drivers/milvus/src/rows.rs):
/// one row per entity (`query`, the query vector's number, when a search
/// has several; `distance` when ranked; its fields, dynamic keys and
/// vectors), a list of names as `name`, the rest flattened.
const MILVUS_HELPER: &str = r##"def milvus_frame(client, endpoint, body=None):
    """One Milvus REST API v2 read; its entities as a DataFrame: distance when ranked, fields, dynamic keys, vectors."""
    body = dict(body or {})
    db = body.get("dbName") or client.db_name
    r = client.post(client.base_url + "/v2/vectordb/" + endpoint, json=body, headers={"DB-Name": db}, timeout=120)
    r.raise_for_status()
    answer = r.json()
    if answer.get("code", 0) != 0:
        raise RuntimeError("Milvus: %s [%s]" % (answer.get("message"), answer.get("code")))
    data = answer.get("data")
    if endpoint.startswith("entities/") and isinstance(data, list):
        frame = pd.DataFrame(data)
        head = []
        topks = answer.get("topks")
        if isinstance(topks, list) and len(topks) > 1:
            frame.insert(0, "query", [i for i, k in enumerate(topks) for _ in range(k)][: len(frame)])
            head.append("query")
        if "distance" in frame.columns:
            head.append("distance")
        return frame[head + [c for c in frame.columns if c not in head]]
    if isinstance(data, list) and all(isinstance(x, str) for x in data):
        return pd.DataFrame({"name": data})
    return pd.json_normalize(data if isinstance(data, (dict, list)) else {"value": data})"##;

/// HelixDB's answers as the driver shows them (crates/drivers/helixdb/src/rows.rs):
/// a Cypher or SQL statement's columns and rows (a column of nodes or of
/// relationships spread as `$id`, `$label`, `$from`, `$to` and their
/// properties), a native query's first returned list.
const HELIXDB_HELPER: &str = r##"def helixdb_frame(client, path, body=None):
    """One HelixDB request (a Cypher, SQL or native query, or a status GET) as a DataFrame."""
    if body is None:
        r = client.get(client.base_url + path)
    else:
        r = client.post(client.base_url + path, json=body)
    r.raise_for_status()
    data = r.json()

    def spread(v):
        if isinstance(v, dict) and v.get("$type") == "node":
            return {"$id": int(v["id"]), "$label": (v.get("labels") or [None])[0], **v.get("properties", {})}
        if isinstance(v, dict) and v.get("$type") == "relationship":
            return {"$id": int(v["id"]), "$label": v.get("type"), "$from": int(v["start"]), "$to": int(v["end"]), **v.get("properties", {})}
        return None

    if isinstance(data, dict) and "columns" in data and "rows" in data:
        cols, rows = data["columns"], data["rows"]
        cells = [row[0] for row in rows if row and row[0] is not None]
        if len(cols) == 1 and cells and all(spread(c) is not None for c in cells):
            return pd.DataFrame([spread(c) for c in cells])
        return pd.DataFrame(rows, columns=cols)
    if path == "/v2/query" and isinstance(data, dict):
        names = ((body or {}).get("query", {}).get("read", {}) or {}).get("returns") or list(data)
        for name in names:
            value = data.get(name)
            if isinstance(value, list):
                return pd.DataFrame([v if isinstance(v, dict) else {name: v} for v in value])
            if value is not None:
                return pd.DataFrame([value if isinstance(value, dict) else {name: value}])
        return pd.DataFrame()
    if isinstance(data, dict):
        lists = [v for v in data.values() if isinstance(v, list)]
        return pd.DataFrame(lists[0]) if len(lists) == 1 else pd.DataFrame([data])
    return pd.DataFrame(data)
"##;

/// A HelixDB cell as the request the export sends, the way the driver's
/// console reads it (crates/drivers/helixdb/src/console.rs): a JSON object
/// is a native query, `METHOD /path` and a body an HTTP request, a line
/// starting with SELECT, INSERT, UPDATE, DELETE or TRUNCATE SQL, anything
/// else Cypher. Only reads: a native read batch (`request_type` read), a
/// SELECT, Cypher without a writing clause, an explain or a status GET.
fn helixdb_cell(src: &str) -> Result<(String, Option<Value>), String> {
    let lines: Vec<&str> = src
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with('#') || t.starts_with("//") || t.starts_with("--"))
        })
        .collect();
    let text = lines.join("\n");
    let text = text.trim().trim_end_matches(';').trim();
    if text.is_empty() {
        return Err("the cell is empty".into());
    }
    let refused = |what: &str| {
        Err(format!(
            "{what} writes: it isn't run from the exported notebook"
        ))
    };
    let native_read = |body: &Value| {
        body.get("request_type").and_then(Value::as_str) == Some("read")
            && body.pointer("/query/read").is_some()
            && body.pointer("/query/write").is_none()
    };
    let strict = |t: &str| {
        serde_json::from_str::<Value>(t).map_err(|_| {
            "its body isn't one strict JSON document (or there are several requests)".to_string()
        })
    };
    let first = text.lines().next().unwrap_or("").trim();
    let word: String = first
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase();
    if text.starts_with('{') {
        let body = strict(text)?;
        return if native_read(&body) {
            Ok(("/v2/query".into(), Some(body)))
        } else {
            refused("the native query")
        };
    }
    let rest = &first[word.len()..];
    let is_request = ["GET", "POST", "PUT", "DELETE", "HEAD", "PATCH"].contains(&word.as_str())
        && rest.starts_with(char::is_whitespace)
        && !rest.trim().is_empty()
        && !rest.trim().contains(char::is_whitespace);
    if is_request {
        let path = rest.trim().to_string();
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        let body_text = text.lines().skip(1).collect::<Vec<_>>().join("\n");
        let body = (!body_text.trim().is_empty())
            .then(|| strict(&body_text))
            .transpose()?;
        let reads = match (word.as_str(), path.split('?').next().unwrap_or("")) {
            ("GET", "/healthz" | "/readyz" | "/health" | "/v2/diagnostics") => true,
            ("POST", "/v2/cypher/explain" | "/v2/sql/explain") => true,
            ("POST", "/v2/query") => body.as_ref().is_some_and(native_read),
            ("POST", "/v2/cypher") => body
                .as_ref()
                .and_then(|b| b.get("query").and_then(Value::as_str))
                .is_some_and(|q| cypher_writes(q).is_none()),
            ("POST", "/v2/sql") => body
                .as_ref()
                .and_then(|b| b.get("query").and_then(Value::as_str))
                .is_some_and(|q| q.trim_start().to_ascii_uppercase().starts_with("SELECT")),
            _ => false,
        };
        if !reads || path.contains("..") || path.contains('%') {
            return refused(&format!("`{word} {path}`"));
        }
        return Ok((path, body));
    }
    if ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"].contains(&word.as_str()) {
        if word != "SELECT" {
            return refused(&format!("the SQL statement ({word})"));
        }
        return Ok(("/v2/sql".into(), Some(json!({ "query": text }))));
    }
    if let Some(clause) = cypher_writes(text) {
        return refused(&format!("the Cypher statement ({clause})"));
    }
    Ok(("/v2/cypher".into(), Some(json!({ "query": text }))))
}

/// The first clause of a Cypher statement that writes or calls out
/// (outside its strings and comments), if any.
fn cypher_writes(q: &str) -> Option<String> {
    let mut code = String::new();
    let mut quote: Option<char> = None;
    let mut chars = q.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(qc) => {
                if c == '\\' {
                    chars.next();
                } else if c == qc {
                    quote = None;
                }
                code.push(' ');
            }
            None if c == '\'' || c == '"' || c == '`' => {
                quote = Some(c);
                code.push(' ');
            }
            None if c == '/' && chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
                code.push('\n');
            }
            None => code.push(c),
        }
    }
    const WRITES: &[&str] = &[
        "CREATE", "MERGE", "SET", "DELETE", "REMOVE", "DETACH", "FOREACH", "LOAD", "CALL",
    ];
    code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|w| w.to_ascii_uppercase())
        .find(|w| WRITES.contains(&w.as_str()))
}

/// Qdrant's answers as the driver shows them (crates/drivers/qdrant/src/rows.rs):
/// one row per point (`id`, `score` when ranked, the payload's fields, one
/// column per vector), with `group_id` for groups and `batch` for batches.
const QDRANT_HELPER: &str = r##"def qdrant_frame(client, method, path, body=None):
    """One Qdrant request; its points as a DataFrame: id, score, payload fields, vectors."""
    r = client.request(method, client.base_url + path, json=body, timeout=120)
    r.raise_for_status()
    data = r.json()
    result = data.get("result", data) if isinstance(data, dict) else data
    if isinstance(result, dict) and isinstance(result.get("groups"), list):
        hits = [("group_id", g.get("id"), h) for g in result["groups"] for h in g.get("hits") or []]
    elif isinstance(result, dict) and isinstance(result.get("points"), list):
        hits = [(None, None, p) for p in result["points"]]
    elif isinstance(result, list) and result and all(isinstance(b, list) or (isinstance(b, dict) and isinstance(b.get("points"), list)) for b in result):
        hits = [("batch", i, p) for i, b in enumerate(result) for p in (b if isinstance(b, list) else b["points"])]
    elif isinstance(result, list) and result and all(isinstance(p, dict) and "id" in p for p in result):
        hits = [(None, None, p) for p in result]
    else:
        for key in ("collections", "aliases", "hits", "pairs"):
            if isinstance(result, dict) and isinstance(result.get(key), list):
                return pd.json_normalize(result[key])
        return pd.json_normalize(result if isinstance(result, (dict, list)) else {"value": result})
    vectors = []
    for _, _, p in hits:
        v = p.get("vector")
        for name in v if isinstance(v, dict) else [] if v is None else ["vector"]:
            if name not in vectors:
                vectors.append(name)
    head = ([hits[0][0]] if hits and hits[0][0] else []) + ["id"]
    if any("score" in p for _, _, p in hits):
        head.append("score")
    rows, fields = [], []
    for extra, value, p in hits:
        row = {extra: value} if extra else {}
        row.update(id=p.get("id"), score=p.get("score"))
        for k, v in (p.get("payload") or {}).items():
            name = "payload." + k if k in head or k in vectors else k
            row[name] = v
            if name not in fields:
                fields.append(name)
        v = p.get("vector")
        row.update(v if isinstance(v, dict) else {} if v is None else {"vector": v})
        rows.append(row)
    return pd.DataFrame(rows, columns=head + fields + vectors)"##;

/// Chroma's answers as the driver shows them (crates/drivers/chroma/src/rows.rs
/// and paths.rs): the console's short paths under the connection's tenant
/// and database (the key's, from `/auth/identity`, when it has none), a
/// collection named by name where Chroma wants its id, and one row per
/// record (`id`, `distance` or `score` when ranked, `document`, `uri`, the
/// metadata keys by name, `embedding`; each field when the answer has it),
/// with `query` for each embedding a query asks about when it asks about
/// several.
const CHROMA_HELPER: &str = r##"def chroma_frame(client, method, path, body=None):
    """One Chroma request (API v2); its records as a DataFrame: id, distance or score, document, uri, metadata keys, embedding."""
    if client.tenant is None or client.database is None:
        who = client.get(client.base_url + "/api/v2/auth/identity", timeout=120)
        who.raise_for_status()
        who = who.json()
        client.tenant = client.tenant or who.get("tenant") or "default_tenant"
        client.database = client.database or next((d for d in who.get("databases") or [] if d and d != "*"), "default_database")
    seg = lambda s: urllib.parse.quote(s, safe="")
    head = path.split("?")[0].strip("/").split("/")[0]
    if path == "/api/v2" or path.startswith(("/api/v2/", "/api/v2?")):
        full = path
    elif head in ("collections", "collections_count"):
        full = "/api/v2/tenants/" + seg(client.tenant) + "/databases/" + seg(client.database) + path
    elif head == "databases":
        full = "/api/v2/tenants/" + seg(client.tenant) + path
    else:
        full = "/api/v2" + path
    route, _, query = full.partition("?")
    parts = route.split("/")
    uuid = r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
    if len(parts) > 9 and parts[3] == "tenants" and parts[7] == "collections" and parts[9] and parts[8] != "by-id" and not re.fullmatch(uuid, parts[8]):
        info = client.get(client.base_url + "/".join(parts[:9]), timeout=120)
        info.raise_for_status()
        parts[8] = info.json()["id"]
        full = "/".join(parts) + ("?" + query if query else "")
    r = client.request(method, client.base_url + full, json=body, timeout=120)
    r.raise_for_status()
    data = r.json() if r.content.strip() else None
    if isinstance(data, dict) and isinstance(data.get("ids"), list) and ("include" in data or "select" in data):
        fields = ("ids", "distances", "scores", "documents", "uris", "metadatas", "embeddings")
        nested = any(isinstance(i, list) for i in data["ids"])
        lists = [{k: (data.get(k) or [None] * len(data["ids"]))[n] for k in fields} for n in range(len(data["ids"]))] if nested else [{k: data.get(k) for k in fields}]
        rank = "distance" if any(b.get("distances") for b in lists) else "score" if any(b.get("scores") for b in lists) else None
        with_docs = any(b.get("documents") is not None for b in lists)
        with_uris = any(u is not None for b in lists for u in b.get("uris") or [])
        with_embeddings = any(b.get("embeddings") is not None for b in lists)
        own = ("id", "distance", "score", "document", "uri", "embedding")
        rows, keys = [], []
        for n, b in enumerate(lists):
            ids = b.get("ids") or []
            at = lambda k, i: b[k][i] if isinstance(b.get(k), list) and i < len(b[k]) else None
            for i, rid in enumerate(ids):
                row = {"query": n} if len(lists) > 1 else {}
                row["id"] = rid
                if rank:
                    row[rank] = at(rank + "s", i)
                if with_docs:
                    row["document"] = at("documents", i)
                if with_uris:
                    row["uri"] = at("uris", i)
                for k, v in (at("metadatas", i) or {}).items():
                    name = "metadata." + k if k in own else k
                    row[name] = v
                    if name not in keys:
                        keys.append(name)
                if with_embeddings:
                    row["embedding"] = at("embeddings", i)
                rows.append(row)
        head = (["query"] if len(lists) > 1 else []) + ["id"] + ([rank] if rank else []) + (["document"] if with_docs else []) + (["uri"] if with_uris else [])
        return pd.DataFrame(rows, columns=head + sorted(keys) + (["embedding"] if with_embeddings else []))
    if isinstance(data, list):
        return pd.json_normalize(data) if data and all(isinstance(x, dict) for x in data) else pd.DataFrame({"value": data})
    if isinstance(data, dict):
        return pd.json_normalize(data)
    name = "count" if route.endswith(("/count", "/collections_count", "/fork_count")) else "value"
    return pd.DataFrame({name: [] if data is None else [data]})"##;

/// Pinecone as its driver reaches it: the control plane (the connection's
/// host, else api.pinecone.io) with the API key and the API version, and
/// each index's records on its own host (`pinecone_frame` looks it up).
fn pinecone_setup(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let mut st = Setup {
        packages: vec!["requests"],
        imports: vec!["import os", "import requests", "import urllib.parse"],
        helpers: vec![PINECONE_HELPER],
        ..Setup::new(Kind::Http(Http::Pinecone))
    };
    let base = if c.host.trim().is_empty() {
        "https://api.pinecone.io".to_string()
    } else {
        http_base(c).trim_end_matches('/').to_string()
    };
    let version = c.opt("api_version").unwrap_or("2026-04");
    st.code.push(format!("{var} = requests.Session()"));
    st.code.push(format!("{var}.base_url = {}", py_lit(&base)));
    st.code.push(format!(
        "{var}.headers[\"Api-Key\"] = {}",
        sec.get("API_KEY", "the API key", true)
    ));
    st.code.push(format!(
        "{var}.headers[\"X-Pinecone-API-Version\"] = {}",
        py_lit(version)
    ));
    // Each index's host, as `GET /indexes/<index>` gives it.
    st.code.push(format!("{var}.hosts = {{}}"));
    st.code.push(format!(
        "{var}.private = {}",
        if c.opt("private_endpoints") == Some("true") {
            "True"
        } else {
            "False"
        }
    ));
    match (c.tls.level, &c.tls.ca_file) {
        (Some(dbine_driver::TlsLevel::Unverified), _) => {
            st.code.push(format!("{var}.verify = False"))
        }
        (_, Some(ca)) => st.code.push(format!("{var}.verify = {}", py_lit(ca))),
        _ => {}
    }
    st
}

/// Pinecone's requests as the driver sends them (crates/drivers/pinecone/src/route.rs)
/// and its answers as it shows them (rows.rs): one row per record (`id`,
/// `score` when ranked, the metadata's keys, `values`, `sparse_values`), a
/// document's fields (API 2026-07) as its columns, the stats one row per
/// namespace, lists one row per item.
const PINECONE_HELPER: &str = r##"PINECONE_DATA = ("query", "vectors", "describe_index_stats", "namespaces", "bulk", "records", "namespace-aliases")


def pinecone_frame(client, method, path, body=None):
    """One Pinecone request, sent where DBine sends it; its records as a DataFrame."""
    bare, _, query = path.partition("?")
    parts = [p for p in bare.split("/") if p]
    params = urllib.parse.parse_qsl(query, keep_blank_values=True)
    # DBine's own `fetch=true` on a list: the listed records are fetched too.
    fetch = method == "GET" and any(k == "fetch" and v.lower() in ("true", "1") for k, v in params)
    params = [(k, v) for k, v in params if k != "fetch"] if fetch else params
    # A document index's browse: `fetch=true&limit=` on documents/list, DBine's too.
    docs_fetch = method == "POST" and parts[-2:] == ["documents", "list"] and any(
        k == "fetch" and v.lower() in ("true", "1") for k, v in params)
    docs_limit = next((int(v) for k, v in params if k == "limit" and v.isdigit()), 100)
    if docs_fetch:
        params = [(k, v) for k, v in params if k not in ("fetch", "limit")]
    headers = {}
    if len(parts) > 2 and parts[0] == "indexes" and parts[2] in PINECONE_DATA:
        host = client.hosts.get(parts[1])
        if host is None:
            r = client.get(client.base_url + "/indexes/" + parts[1], timeout=60)
            r.raise_for_status()
            d = r.json()
            host = (d.get("private_host") if client.private else None) or d["host"]
            client.hosts[parts[1]] = host
        if "://" not in host:
            host = client.base_url.split("://")[0] + "://" + host
        url = host.rstrip("/") + "/" + "/".join(parts[2:])
        if (parts[2] == "namespaces" and "documents" in parts[3:]) or parts[2] == "namespace-aliases":
            headers["X-Pinecone-API-Version"] = "2026-07"
    else:
        url = client.base_url + bare
    # Pinecone takes a POST's body as JSON, an empty one too.
    body = {} if body is None and method == "POST" else body
    if docs_fetch:
        docs, token = [], None
        while len(docs) < docs_limit:
            page = dict(body or {})
            page["limit"] = min(100, docs_limit - len(docs))
            if token:
                page["pagination_token"] = token
            r = client.post(url, json=page, headers=headers, timeout=120)
            r.raise_for_status()
            listed = r.json()
            ids = [d["_id"] for d in listed.get("documents", [])]
            if not ids:
                break
            r = client.post(url.rsplit("/documents/", 1)[0] + "/documents/fetch", json={"ids": ids}, headers=headers, timeout=120)
            r.raise_for_status()
            got = r.json().get("documents", {})
            docs.extend(got[i] for i in ids if i in got)
            token = (listed.get("pagination") or {}).get("next")
            if not token:
                break
        data = {"documents": {d["_id"]: d for d in docs[:docs_limit]}}
    else:
        r = client.request(method, url, params=params, json=body, headers=headers, timeout=120)
        r.raise_for_status()
        data = r.json() if r.content else {}
    if fetch and isinstance(data, dict) and isinstance(data.get("vectors"), list):
        ids = [("ids", v["id"]) for v in data["vectors"]]
        data = {"vectors": {}}
        if ids:
            ns = [(k, v) for k, v in params if k == "namespace"]
            r = client.get(url.rsplit("/", 1)[0] + "/fetch", params=ids + ns, timeout=120)
            r.raise_for_status()
            data = r.json()
    recs = None
    if isinstance(data, dict):
        result = data.get("result")
        if isinstance(data.get("matches"), list):
            recs = data["matches"]
        elif isinstance(data.get("vectors"), dict):
            recs = list(data["vectors"].values())
        elif isinstance(data.get("documents"), dict):
            recs = list(data["documents"].values())
        elif isinstance(result, dict) and isinstance(result.get("hits"), list):
            recs = result["hits"]
        elif isinstance(data.get("vectors"), list) or isinstance(data.get("documents"), list):
            items = data["vectors"] if isinstance(data.get("vectors"), list) else data["documents"]
            return pd.DataFrame({"id": [i.get("id", i.get("_id")) for i in items]})
        elif isinstance(data.get("namespaces"), dict):
            return pd.DataFrame([{"namespace": n or "__default__", "vectorCount": v.get("vectorCount")} for n, v in data["namespaces"].items()], columns=["namespace", "vectorCount"])
        else:
            for key in ("indexes", "collections", "data", "namespaces"):
                if isinstance(data.get(key), list):
                    return pd.json_normalize(data[key])
    if recs is None:
        return pd.json_normalize(data if isinstance(data, (dict, list)) else {"value": data})
    rows, fields = [], []
    for x in recs:
        if "_id" in x and "metadata" not in x and "fields" not in x:
            # A document: its fields beside `_id` and `_score`, as the driver shows them.
            row = {"_id": x["_id"], "_score": x.get("_score")}
            meta, values, sparse = {k: v for k, v in x.items() if k not in ("_id", "_score")}, None, None
        else:
            row = {"id": x.get("id", x.get("_id")), "score": x.get("score", x.get("_score"))}
            meta = x.get("metadata", x.get("fields")) or {}
            values = x.get("values") or None
            sparse = x.get("sparseValues") or x.get("sparse_values") or None
        for k, v in meta.items():
            name = "metadata." + k if k in ("id", "score", "values", "sparse_values") else k
            row[name] = v
            if name not in fields:
                fields.append(name)
        if values is not None:
            row["values"] = values
        if sparse is not None:
            row["sparse_values"] = sparse
        rows.append(row)
    idk, sk = ("_id", "_score") if any("_id" in r for r in rows) else ("id", "score")
    head = [idk] + ([sk] if any(r.get(sk) is not None for r in rows) else [])
    vectors = [c for c in ("values", "sparse_values") if any(c in r for r in rows)]
    return pd.DataFrame(rows, columns=head + fields + vectors)"##;

/// Weaviate's answers as the driver shows them (crates/drivers/weaviate/src/rows.rs):
/// one row per object (`class` when several, `id`, `distance`, `certainty`
/// and `score` when ranked, the properties, the rest of `_additional` as
/// `_additional.<key>`, one column per vector); an Aggregate's groups as
/// they come.
const WEAVIATE_HELPER: &str = r##"def weaviate_rows(objects, classes=None):
    """Objects (REST's, or GraphQL's with their _additional) as a DataFrame."""
    head, fields, vectors, rows = ["id"], [], [], []
    for cls, o in objects:
        add = o.get("_additional") or {}
        row = {"id": o.get("id", add.get("id"))}
        if classes and len(classes) > 1:
            row["class"] = cls
            if "class" not in head:
                head.insert(0, "class")
        for rank in ("distance", "certainty", "score"):
            if add.get(rank) is not None:
                row[rank] = add[rank]
                if rank not in head:
                    head.append(rank)
        props = o.get("properties") if "properties" in o else {k: v for k, v in o.items() if k != "_additional"}
        for k, v in (props or {}).items():
            row[k] = v
            if k not in fields:
                fields.append(k)
        for k, v in add.items():
            if k in ("id", "distance", "certainty", "score", "vector", "vectors"):
                continue
            row["_additional." + k] = v
            if "_additional." + k not in fields:
                fields.append("_additional." + k)
        named = dict(o.get("vectors") or add.get("vectors") or {})
        if o.get("vector") or add.get("vector"):
            named = {"vector": o.get("vector") or add.get("vector"), **named}
        for k, v in named.items():
            row[k] = v
            if k not in vectors:
                vectors.append(k)
        rows.append(row)
    return pd.DataFrame(rows, columns=head + fields + vectors)


def weaviate_graphql(client, query):
    """One Weaviate GraphQL query: Get's objects as rows; Aggregate's groups as they come."""
    r = client.post(client.base_url + "/v1/graphql", json={"query": query}, timeout=120)
    r.raise_for_status()
    data = r.json()
    if data.get("errors"):
        raise RuntimeError("; ".join(e.get("message", "") for e in data["errors"]))
    objects, classes, frames = [], [], []
    for op, by_class in (data.get("data") or {}).items():
        for cls, items in (by_class or {}).items():
            if op == "Get":
                classes.append(cls)
                objects += [(cls, o) for o in items or []]
            else:
                frames.append(pd.json_normalize(items or []))
    if frames and not objects:
        return pd.concat(frames, ignore_index=True) if len(frames) > 1 else frames[0]
    return weaviate_rows(objects, classes)


def weaviate_frame(client, method, path, body=None):
    """One Weaviate REST request; its objects as a DataFrame: id, properties, vectors."""
    r = client.request(method, client.base_url + path, json=body, timeout=120)
    r.raise_for_status()
    data = r.json() if r.content else {}
    if isinstance(data, dict) and isinstance(data.get("objects"), list):
        return weaviate_rows([(o.get("class"), o) for o in data["objects"]])
    if isinstance(data, dict) and "properties" in data and "id" in data:
        return weaviate_rows([(data.get("class"), data)])
    for key in ("classes", "aliases", "nodes", "statistics", "tenants"):
        if isinstance(data, dict) and isinstance(data.get(key), list):
            return pd.json_normalize(data[key])
    return pd.json_normalize(data if isinstance(data, (dict, list)) else {"value": data})"##;

const DYNAMO_HELPER: &str = r##"def dynamo_frame(client, statement):
    """A PartiQL statement, every page, as a DataFrame."""
    des, items, token = TypeDeserializer(), [], None
    while True:
        page = client.execute_statement(Statement=statement, **({"NextToken": token} if token else {}))
        items += [{k: des.deserialize(v) for k, v in item.items()} for item in page.get("Items", [])]
        token = page.get("NextToken")
        if not token:
            return pd.DataFrame(items)"##;

/// Power BI / Fabric semantic models: the cloud's REST API and the model by
/// name (`<workspace> › <model>` as DBine lists it, or the connection's
/// workspace), signed in with azure-identity as the connection does in
/// DBine. Cells run through `executeQueries` (any license; up to 100,000
/// rows per query).
fn powerbi_setup(c: &PyConn, var: &str, sec: &mut Secrets) -> Setup {
    let mut st = Setup {
        packages: vec!["requests", "azure-identity"],
        imports: vec!["import os", "import requests", "import azure.identity"],
        helpers: vec![POWERBI_HELPER],
        ..Setup::new(Kind::PowerBi)
    };
    let (base, scope) = match c.opt("cloud").unwrap_or("public") {
        "gcc" => (
            "https://api.powerbigov.us/v1.0/myorg",
            "https://analysis.usgovcloudapi.net/powerbi/api/.default",
        ),
        "gcc_high" => (
            "https://api.high.powerbigov.us/v1.0/myorg",
            "https://high.analysis.usgovcloudapi.net/powerbi/api/.default",
        ),
        "dod" => (
            "https://api.mil.powerbigov.us/v1.0/myorg",
            "https://mil.analysis.usgovcloudapi.net/powerbi/api/.default",
        ),
        "china" => (
            "https://api.powerbi.cn/v1.0/myorg",
            "https://analysis.chinacloudapi.cn/powerbi/api/.default",
        ),
        _ => (
            "https://api.powerbi.com/v1.0/myorg",
            "https://analysis.windows.net/powerbi/api/.default",
        ),
    };
    // The database is the model, as DBine lists it: `<workspace> › <model>`
    // when the connection doesn't name a workspace.
    let (workspace, model) = match c.database.split_once(" › ") {
        Some((w, m)) if c.opt("workspace").is_none() => (Some(w.to_string()), m.to_string()),
        _ => (c.opt("workspace").map(str::to_string), c.database.clone()),
    };
    let workspace = workspace.filter(|w| w != "Mi área de trabajo" && !w.is_empty());
    let tenant = c.opt("tenant").map(py_lit);
    let credential = match c.auth.as_deref() {
        Some("entra_sp") => format!(
            "azure.identity.ClientSecretCredential({}, {}, {})",
            tenant.clone().unwrap_or_else(|| sec.get(
                "TENANT",
                "the tenant (GUID or domain)",
                true
            )),
            sec.get("CLIENT_ID", "the service principal's client ID", true),
            sec.get("CLIENT_SECRET", "the service principal's secret", true)
        ),
        Some("entra_sp_cert") => format!(
            "azure.identity.CertificateCredential({}, {}, {}, password={})",
            tenant.clone().unwrap_or_else(|| sec.get(
                "TENANT",
                "the tenant (GUID or domain)",
                true
            )),
            sec.get("CLIENT_ID", "the service principal's client ID", true),
            sec.get(
                "CLIENT_CERTIFICATE",
                "the path of the service principal's certificate (a PEM or PFX file)",
                true
            ),
            sec.get(
                "CLIENT_CERTIFICATE_PASSWORD",
                "the certificate's password (optional)",
                false
            )
        ),
        Some("entra_default") | Some("entra_msi") => {
            "azure.identity.DefaultAzureCredential()".into()
        }
        Some("token") => {
            st.notes.push(format!("«{}» uses a pasted access token in DBine: put a current one for Power BI in its variable (it isn't refreshed).", c.name));
            "None".into()
        }
        _ => format!(
            "azure.identity.InteractiveBrowserCredential({})",
            kwargs(&[("tenant_id", tenant)])
        ),
    };
    st.code.push(format!("{var} = requests.Session()"));
    st.code.push(format!("{var}.base_url = {}", py_lit(base)));
    st.code.push(format!("{var}.scope = {}", py_lit(scope)));
    st.code.push(format!("{var}.credential = {credential}"));
    if c.auth.as_deref() == Some("token") {
        st.code.push(format!(
            "{var}.token = {}",
            sec.get("ACCESS_TOKEN", "an access token for Power BI", true)
        ));
    }
    st.code.push(format!(
        "{var}.workspace = {}",
        workspace.as_deref().map_or("None".into(), py_lit)
    ));
    st.code.push(format!("{var}.model = {}", py_lit(&model)));
    st
}

const POWERBI_HELPER: &str = r##"def dax_frame(client, dax):
    """A DAX query on the client's semantic model (executeQueries) as a DataFrame."""
    token = client.credential.get_token(client.scope).token if client.credential else client.token
    client.headers["Authorization"] = "Bearer " + token
    base = client.base_url
    if client.workspace:
        name = client.workspace.replace("'", "''")
        r = client.get(base + "/groups", params={"$filter": "name eq '" + name + "'"}, timeout=120)
        r.raise_for_status()
        base += "/groups/" + r.json()["value"][0]["id"]
    r = client.get(base + "/datasets", timeout=120)
    r.raise_for_status()
    model = next(d["id"] for d in r.json()["value"] if d["name"] == client.model)
    body = {"queries": [{"query": dax}], "serializerSettings": {"includeNulls": True}}
    r = client.post(base + "/datasets/" + model + "/executeQueries", json=body, timeout=600)
    r.raise_for_status()
    result = r.json()["results"][0]
    if "error" in result:
        raise RuntimeError(result["error"])
    return pd.DataFrame(result["tables"][0]["rows"])"##;

const FLIGHT_HELPER: &str = r##"def flight_frame(conn, sql):
    with conn.cursor() as cur:
        cur.execute(sql)
        return cur.fetch_df()"##;

// ---------------------------------------------------------------------------
// Cells.

/// A MongoDB shell call DBine accepts that maps to pymongo directly.
#[derive(Debug, PartialEq)]
enum MongoCall {
    Find {
        coll: String,
        args: Vec<Value>,
        chain: Vec<(String, Value)>,
    },
    Aggregate {
        coll: String,
        pipeline: Value,
    },
}

/// The text of a balanced `( … )` starting at `open` (an index of `(`), and the index after it.
fn balanced(s: &[char], open: usize) -> Option<(String, usize)> {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    let mut i = open;
    while i < s.len() {
        let c = s[i];
        if let Some(q) = quote {
            if c == '\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
        } else if c == '(' || c == '[' || c == '{' {
            depth += 1;
        } else if c == ')' || c == ']' || c == '}' {
            depth -= 1;
            if depth == 0 {
                return Some((s[open + 1..i].iter().collect(), i + 1));
            }
        }
        i += 1;
    }
    None
}

/// `db.coll.find(…)…` / `db.getCollection("c").aggregate([…])` with strict
/// JSON arguments; anything else (relaxed JSON, shell constructors, several
/// statements, other methods) isn't mapped.
fn mongo_call(src: &str) -> Option<MongoCall> {
    let text: String = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim().trim_end_matches(';').trim();
    let rest = text.strip_prefix("db")?.trim_start();
    let chars: Vec<char> = rest.chars().collect();
    let mut i = 0;
    let coll;
    if rest.starts_with(".getCollection(") {
        let (arg, next) = balanced(&chars, ".getCollection".len())?;
        coll = serde_json::from_str::<String>(arg.trim()).ok()?;
        i = next;
    } else {
        if chars.first() != Some(&'.') {
            return None;
        }
        i += 1;
        let start = i;
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '-')
        {
            i += 1;
        }
        coll = chars[start..i].iter().collect();
    }
    if coll.is_empty() {
        return None;
    }
    let mut calls: Vec<(String, String)> = Vec::new();
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i == chars.len() {
            break;
        }
        if chars[i] != '.' {
            return None;
        }
        i += 1;
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        let name: String = chars[start..i].iter().collect();
        if chars.get(i) != Some(&'(') {
            return None;
        }
        let (arg, next) = balanced(&chars, i)?;
        calls.push((name, arg));
        i = next;
    }
    let parse_args = |a: &str| -> Option<Vec<Value>> {
        serde_json::from_str::<Value>(&format!("[{a}]"))
            .ok()?
            .as_array()
            .cloned()
    };
    let (first, rest) = calls.split_first()?;
    match first.0.as_str() {
        "find" => {
            let args = parse_args(&first.1)?;
            if args.len() > 2 || args.iter().any(|a| !a.is_object()) {
                return None;
            }
            let mut chain = Vec::new();
            for (m, a) in rest {
                let mut v = parse_args(a)?;
                match (m.as_str(), v.len()) {
                    ("sort", 1) if v[0].is_object() => chain.push((m.clone(), v.remove(0))),
                    ("limit" | "skip", 1) if v[0].is_u64() => chain.push((m.clone(), v.remove(0))),
                    ("toArray" | "pretty", 0) => {}
                    _ => return None,
                }
            }
            Some(MongoCall::Find { coll, args, chain })
        }
        "aggregate" => {
            let mut args = parse_args(&first.1)?;
            if args.is_empty()
                || args.len() > 2
                || !args[0].is_array()
                || rest.iter().any(|(m, _)| m != "toArray")
            {
                return None;
            }
            Some(MongoCall::Aggregate {
                coll,
                pipeline: args.remove(0),
            })
        }
        _ => None,
    }
}

/// Extended JSON markers pymongo wouldn't read from a plain dict.
fn has_extended_json(v: &Value) -> bool {
    match v {
        Value::Object(o) => {
            o.keys().any(|k| {
                matches!(
                    k.as_str(),
                    "$oid"
                        | "$date"
                        | "$numberLong"
                        | "$numberDecimal"
                        | "$numberInt"
                        | "$numberDouble"
                        | "$regex"
                        | "$regularExpression"
                        | "$binary"
                        | "$timestamp"
                        | "$uuid"
                )
            }) || o.values().any(has_extended_json)
        }
        Value::Array(a) => a.iter().any(has_extended_json),
        _ => false,
    }
}

/// A JSON argument for pymongo: a literal, or `json_util.loads(…)` for extended JSON.
fn mongo_arg(v: &Value, imports: &mut BTreeSet<&'static str>) -> String {
    if has_extended_json(v) {
        imports.insert("from bson import json_util");
        format!("json_util.loads({})", py_lit(&v.to_string()))
    } else {
        py_value(v)
    }
}

/// Whether a Qdrant request only reads, as the driver's read-only
/// connections decide it (crates/drivers/qdrant/src/readonly.rs): any `GET`,
/// and `POST` to [`QDRANT_POST_READS`]. A path a URL parser could read
/// another way (dot segments, `%`, `\`, `#`, empty segments) is refused
/// whatever its method.
fn qdrant_reads(method: &str, path: &str) -> Result<bool, String> {
    let segments = safe_segments(method, path)?;
    Ok(match method {
        "GET" => true,
        "POST" => {
            segments.len() > 2
                && segments[0] == "collections"
                && QDRANT_POST_READS.contains(&segments[2..].join("/").as_str())
        }
        _ => false,
    })
}

/// The segments of a path no URL parser reads another way, or why not (dot
/// segments, `%`, `\`, `#`, empty segments), as the drivers' read-only
/// checks refuse them whatever the method.
fn safe_segments<'a>(method: &str, path: &'a str) -> Result<Vec<&'a str>, String> {
    let p = path.split('?').next().unwrap_or_default();
    let p = p.strip_suffix('/').unwrap_or(p);
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    // Without the leading slash or with nothing after it: one empty segment.
    let rest = p.strip_prefix('/').unwrap_or_default();
    let segments: Vec<&str> = rest.split('/').collect();
    if rest.contains(unsafe_char)
        || path.contains('#')
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!("`{method} {path}` has a path a URL parser could read another way (`.` or `..`, `%`, `\\`, `#` or an empty segment): it isn't run from the exported notebook"));
    }
    Ok(segments)
}

/// Whether a Chroma request only reads, as the driver's read-only
/// connections decide it (crates/drivers/chroma/src/readonly.rs, on the path
/// paths.rs makes of it): any `GET` of the API, and `POST` to a collection's
/// [`CHROMA_POST_READS`]. A path a URL parser could read another way is
/// refused whatever its method.
fn chroma_reads(method: &str, path: &str) -> Result<bool, String> {
    let p = path.split('?').next().unwrap_or_default();
    let p = p.strip_suffix('/').unwrap_or(p);
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    let rest = p.strip_prefix('/').unwrap_or_default();
    let segments: Vec<&str> = rest.split('/').collect();
    if rest.contains(unsafe_char)
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!("`{method} {path}` has a path a URL parser could read another way (`.` or `..`, `%`, `\\`, `#` or an empty segment): it isn't run from the exported notebook"));
    }
    // The path the driver sends (paths.rs `absolute`), with any tenant and
    // database: only its shape is checked.
    let full: Vec<&str> = match segments.first().copied() {
        Some("api") if segments.get(1) == Some(&"v2") => segments.clone(),
        Some("collections" | "collections_count") => [
            &["api", "v2", "tenants", "t", "databases", "d"][..],
            &segments,
        ]
        .concat(),
        Some("databases") => [&["api", "v2", "tenants", "t"][..], &segments].concat(),
        _ => [&["api", "v2"][..], &segments].concat(),
    };
    Ok(match method {
        "GET" => true,
        "POST" => {
            full.len() == 9
                && full[2] == "tenants"
                && full[4] == "databases"
                && full[6] == "collections"
                && CHROMA_POST_READS.contains(&full[8])
        }
        _ => false,
    })
}

/// Whether a Pinecone request only reads, as the driver's read-only
/// connections decide it (crates/drivers/pinecone/src/readonly.rs): any
/// `GET`, a `POST` to [`PINECONE_POST_READS`] or an integrated index's
/// search, and a document index's searches, fetches and lists (API 2026-07).
fn pinecone_reads(method: &str, path: &str) -> Result<bool, String> {
    let segments = safe_segments(method, path)?;
    Ok(match method {
        "GET" => true,
        "POST" => match segments.as_slice() {
            ["indexes", _, "records", "namespaces", _, "search"] => true,
            ["indexes", _, "namespaces", _, "documents", op] => {
                PINECONE_DOCUMENT_READS.contains(op)
            }
            ["indexes", _, op @ ..] => PINECONE_POST_READS.contains(&op.join("/").as_str()),
            _ => false,
        },
        _ => false,
    })
}

/// A Pinecone request with the connection's namespace where the driver puts
/// the tab's (see [`PINECONE_NAMESPACE_IN_BODY`]), unless it names one; the
/// default namespace (`""`, `__default__`) adds none.
fn pinecone_namespace(
    method: &str,
    path: String,
    body: Option<Value>,
    namespace: &str,
) -> (String, Option<Value>) {
    let ns = namespace.trim();
    let segments: Vec<&str> = path
        .split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .collect();
    // `["", "indexes", <index>, op…]`
    if ns.is_empty() || ns == "__default__" || segments.len() < 4 || segments[1] != "indexes" {
        return (path, body);
    }
    let op = format!("/{}", segments[3..].join("/"));
    let op = op.trim_end_matches('/');
    if method == "POST" && PINECONE_NAMESPACE_IN_BODY.contains(&op) {
        let mut o = match body {
            None => serde_json::Map::new(),
            Some(Value::Object(o)) => o,
            other => return (path, other),
        };
        o.entry("namespace").or_insert_with(|| json!(ns));
        return (path, Some(Value::Object(o)));
    }
    let named = path.split_once('?').is_some_and(|(_, q)| {
        q.split('&')
            .any(|kv| kv.split('=').next() == Some("namespace"))
    });
    if method == "GET" && PINECONE_NAMESPACE_IN_QUERY.contains(&op) && !named {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut enc = String::new();
        for b in ns.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                enc.push(b as char);
            } else {
                enc.push_str(&format!("%{b:02X}"));
            }
        }
        return (format!("{path}{sep}namespace={enc}"), body);
    }
    (path, body)
}

/// The endpoint of a Milvus read, as the driver's read-only connections
/// decide it (crates/drivers/milvus/src/readonly.rs): `POST` to
/// `/v2/vectordb/<endpoint>` (or the short `/<endpoint>`) of
/// [`MILVUS_READS`]. A path a URL parser could read another way is refused.
fn milvus_endpoint(method: &str, path: &str) -> Result<String, String> {
    let rest = path.strip_prefix('/').unwrap_or(path);
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#' | '?') || c.is_control() || c.is_whitespace();
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let segments: Vec<&str> = rest.split('/').collect();
    if rest.is_empty()
        || rest.contains(unsafe_char)
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!("`{method} {path}` has a path a URL parser could read another way (`.` or `..`, `%`, `\\`, `#`, `?` or an empty segment): it isn't run from the exported notebook"));
    }
    let tail = match segments.as_slice() {
        ["v2", "vectordb", tail @ ..] if !tail.is_empty() => tail.join("/"),
        ["v2", ..] | ["v1", ..] => String::new(),
        all => all.join("/"),
    };
    if method == "POST" && MILVUS_READS.contains(&tail.as_str()) {
        Ok(tail)
    } else {
        Err(format!(
            "`{method} {path}` changes data or settings: it isn't run from the exported notebook"
        ))
    }
}

/// Where a Weaviate connection's gRPC API is, as the driver works it out
/// (crates/drivers/weaviate/src/grpc/mod.rs, `address`): `grpc_host` (with
/// its own port) or the server's name, Weaviate Cloud's own name for it
/// (`grpc-<host>`, `<id>.grpc.<domain>`); `grpc_port`, else 443 on Weaviate
/// Cloud and 50051 elsewhere.
fn weaviate_grpc_address(c: &PyConn) -> (String, u16) {
    fn split(h: &str) -> (String, Option<u16>) {
        let h = h.split_once("://").map_or(h, |(_, r)| r);
        let h = h.split('/').next().unwrap_or_default();
        match h.rsplit_once(':') {
            Some((n, p)) if !n.contains(':') => (n.to_string(), p.parse().ok()),
            _ => (h.trim_matches(['[', ']']).to_string(), None),
        }
    }
    let port = c
        .opt("grpc_port")
        .and_then(|p| p.trim().parse::<u16>().ok());
    let (host, own, cloud) = match c.opt("grpc_host") {
        Some(h) => {
            let (n, p) = split(h);
            let cloud = n.ends_with(".weaviate.cloud") || n.ends_with(".weaviate.network");
            (n, p, cloud)
        }
        None => {
            let (n, _) = split(&http_base(c));
            let lower = n.to_ascii_lowercase();
            if lower.ends_with(".weaviate.network") {
                let (id, domain) = n.split_once('.').unwrap_or((&n, ""));
                (format!("{id}.grpc.{domain}"), None, true)
            } else if lower.ends_with(".weaviate.cloud") && !lower.starts_with("grpc-") {
                (format!("grpc-{n}"), None, true)
            } else {
                (n, None, false)
            }
        }
    };
    (
        host,
        port.or(own).unwrap_or(if cloud { 443 } else { 50051 }),
    )
}

/// The SEARCH and AGGREGATE cells: Weaviate's gRPC requests, sent with its
/// official client (weaviate-client v4), and their answers as the driver
/// shows them (crates/drivers/weaviate/src/rows.rs).
const WEAVIATE_GRPC_HELPER: &str = r##"def weaviate_grpc(client):
    """The official client (weaviate-client v4, which searches over gRPC) for the SEARCH and AGGREGATE cells, opened once."""
    if getattr(client, "grpc_client", None) is None:
        import atexit
        from urllib.parse import urlparse
        from weaviate.classes.init import Auth
        rest = urlparse(client.base_url)
        secure = rest.scheme == "https"
        key = client.headers.get("Authorization", "").removeprefix("Bearer ").strip()
        host, port = client.grpc_address
        client.grpc_client = weaviate.connect_to_custom(
            http_host=rest.hostname, http_port=rest.port or (443 if secure else 80), http_secure=secure,
            grpc_host=host, grpc_port=port, grpc_secure=secure,
            auth_credentials=Auth.api_key(key) if key else None,
        )
        atexit.register(client.grpc_client.close)
    return client.grpc_client


def weaviate_value(v):
    """A property's value (gRPC's Value) as REST's JSON gives it."""
    kind = v.WhichOneof("kind")
    if kind in (None, "null_value"):
        return None
    if kind == "object_value":
        return {k: weaviate_value(x) for k, x in v.object_value.fields.items()}
    if kind == "list_value":
        values = v.list_value
        which = values.WhichOneof("kind")
        if which is None:
            return []
        if which == "number_values":
            raw = values.number_values.values
            return list(struct.unpack(f"<{len(raw) // 8}d", raw))
        if which == "int_values":
            raw = values.int_values.values
            return list(struct.unpack(f"<{len(raw) // 8}q", raw))
        if which == "object_values":
            return [{k: weaviate_value(x) for k, x in o.fields.items()} for o in values.object_values.values]
        return list(getattr(values, which).values)
    if kind == "geo_value":
        return {"latitude": v.geo_value.latitude, "longitude": v.geo_value.longitude}
    if kind == "phone_value":
        return json_format.MessageToDict(v.phone_value)
    return getattr(v, kind)


def weaviate_vector(v):
    """A vector of the answer: its floats, or a list of them per object (multi-vector)."""
    raw = v.vector_bytes
    if v.type == 2:  # VECTOR_TYPE_MULTI_FP32: the inner vectors' size first
        dim = struct.unpack("<H", raw[:2])[0]
        floats = struct.unpack(f"<{(len(raw) - 2) // 4}f", raw[2:])
        return [list(floats[i:i + dim]) for i in range(0, len(floats), dim)]
    return list(struct.unpack(f"<{len(raw) // 4}f", raw))


def weaviate_search(client, request):
    """One Weaviate SEARCH: its SearchRequest (JSON) sent over gRPC with the official client; its objects as a DataFrame."""
    from weaviate.proto.v1 import search_get_pb2
    req = json_format.Parse(request, search_get_pb2.SearchRequest())
    req.uses_123_api = req.uses_125_api = req.uses_127_api = True
    req.metadata.uuid = True
    # The client's own Search call (its key, TLS and retries): Weaviate's
    # clients have no public method that takes a SearchRequest.
    reply = weaviate_grpc(client)._connection.grpc_search(req)

    def row(r, group=None):
        m = r.metadata
        o = {"id": m.id}
        for rank in ("distance", "certainty", "score"):
            if getattr(m, rank + "_present"):
                o[rank] = getattr(m, rank)
        if group is not None:
            o["_additional.group"] = group
        for k, x in r.properties.non_ref_props.fields.items():
            o[k] = weaviate_value(x)
        for ref in r.properties.ref_props:
            o.setdefault(ref.prop_name, []).extend(
                {"beacon": f"weaviate://localhost/{t.target_collection}/{t.metadata.id}"} for t in ref.properties
            )
        if m.vector_bytes:
            o["vector"] = list(struct.unpack(f"<{len(m.vector_bytes) // 4}f", m.vector_bytes))
        for v in m.vectors:
            o[v.name] = weaviate_vector(v)
        return o

    rows = [row(r) for r in reply.results]
    rows += [row(r, g.name) for g in reply.group_by_results for r in g.objects]
    return pd.DataFrame(rows)


def weaviate_aggregate(client, request):
    """One Weaviate AGGREGATE: its AggregateRequest (JSON) sent over gRPC with the official client; one row, or one per group."""
    from weaviate.proto.v1 import aggregate_pb2
    req = json_format.Parse(request, aggregate_pb2.AggregateRequest())
    reply = json_format.MessageToDict(weaviate_grpc(client)._connection.grpc_aggregate(req))

    def num(v):
        return int(v) if isinstance(v, str) and v.lstrip("-").isdigit() else v

    def row(g):
        o = {}
        if "groupedBy" in g:
            by = dict(g["groupedBy"])
            o["groupedBy.path"] = by.pop("path", None)
            o["groupedBy.value"] = next(iter(by.values()), None)
        o["meta.count"] = num(g.get("objectsCount"))
        for a in g.get("aggregations", {}).get("aggregations", []):
            stats = next((v for k, v in a.items() if k != "property"), {})
            for k, v in (stats or {}).items():
                o[f"{a['property']}.{k}"] = num(v)
        return o

    if "singleResult" in reply:
        rows = [row(reply["singleResult"])]
    else:
        rows = [row(g) for g in reply.get("groupedResults", {}).get("groups", [])]
    return pd.DataFrame(rows)"##;

/// A Weaviate cell, as the export runs it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum WeaviateCell {
    /// A `SEARCH`: gRPC's `SearchRequest` as JSON (gRPC's `Search` can't
    /// write).
    Search(String),
    /// An `AGGREGATE`: gRPC's `AggregateRequest` as JSON.
    Aggregate(String),
    /// A GraphQL query (Weaviate's GraphQL has no mutations).
    Graphql(String),
    /// A REST read: its method, path and body.
    Rest(String, String, Option<Value>),
}

/// Whether a GraphQL document has a `mutation` or `subscription`
/// operation: the driver's read-only connections refuse them
/// (crates/drivers/weaviate/src/readonly.rs, `graphql_reads`).
fn graphql_writes(text: &str) -> bool {
    let b = text.as_bytes();
    let (mut depth, mut i) = (0i32, 0);
    while i < b.len() {
        match b[i] {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => {
                let block = text[i..].starts_with("\"\"\"");
                i += if block { 3 } else { 1 };
                while i < b.len() {
                    if b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if (block && text[i..].starts_with("\"\"\"")) || (!block && b[i] == b'"') {
                        i += if block { 2 } else { 0 };
                        break;
                    }
                    i += 1;
                }
            }
            b'{' | b'(' | b'[' => depth += 1,
            b'}' | b')' | b']' => depth -= 1,
            c if depth == 0 && (c.is_ascii_alphabetic() || c == b'_') => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                if matches!(&text[start..i], "mutation" | "subscription") {
                    return true;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// Whether a Weaviate REST request only reads, as the driver's read-only
/// connections decide it: `GET` and `HEAD`, and the `POST`s that read
/// (GraphQL queries through `/v1/graphql`, an object's validation, a role's
/// permission check). A path a URL parser could read another way is
/// refused whatever its method.
fn weaviate_reads(method: &str, path: &str, body: Option<&Value>) -> Result<bool, String> {
    let p = path.split('?').next().unwrap_or_default();
    let p = p.strip_suffix('/').unwrap_or(p);
    let unsafe_char =
        |c: char| matches!(c, '%' | '\\' | '#') || c.is_control() || c.is_whitespace();
    let rest = p.strip_prefix('/').unwrap_or_default();
    let segments: Vec<&str> = rest.split('/').collect();
    if !p.starts_with('/')
        || rest.contains(unsafe_char)
        || path.contains('#')
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(format!("`{method} {path}` has a path a URL parser could read another way (`.` or `..`, `%`, `\\`, `#` or an empty segment): it isn't run from the exported notebook"));
    }
    let queries = |b: Option<&Value>| -> Option<Vec<String>> {
        let one = |q: &Value| q.get("query").and_then(Value::as_str).map(str::to_string);
        match b? {
            Value::Array(items) => items.iter().map(one).collect(),
            other => Some(vec![one(other)?]),
        }
    };
    Ok(match (method, segments.as_slice()) {
        ("GET" | "HEAD", _) => true,
        ("POST", ["v1", "graphql"] | ["v1", "graphql", "batch"]) => {
            queries(body).is_some_and(|qs| !qs.is_empty() && qs.iter().all(|q| !graphql_writes(q)))
        }
        ("POST", ["v1", "objects", "validate"]) => true,
        // REST's search API (a preview from Weaviate 1.39).
        ("POST", ["v1", "search", _, _] | ["v1", "aggregate", _]) => true,
        ("POST", ["v1", "authz", "roles", _, "has-permission"]) => true,
        _ => false,
    })
}

/// A Weaviate cell's `SEARCH` or `AGGREGATE` (its keyword, then one JSON
/// object, comment lines above them aside): `None` when it isn't one.
fn weaviate_call(text: &str) -> Option<Result<WeaviateCell, String>> {
    let mut rest = text;
    while let Some(line) = rest.lines().next() {
        let t = line.trim();
        if !t.is_empty() && !t.starts_with('#') && !t.starts_with("//") {
            break;
        }
        rest = rest.get(line.len() + 1..).unwrap_or_default();
    }
    let rest = rest.trim();
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    let keyword = word.to_ascii_uppercase();
    if keyword != "SEARCH" && keyword != "AGGREGATE" {
        return None;
    }
    let body = rest[word.len()..].trim();
    if !(body.is_empty()
        || body.starts_with('{')
        || rest[word.len()..].starts_with(char::is_whitespace))
    {
        return None;
    }
    let mut it = serde_json::Deserializer::from_str(body).into_iter::<Value>();
    if !matches!(it.next(), Some(Ok(Value::Object(_)))) {
        return Some(Err(format!(
            "{keyword} takes Weaviate's request as one JSON object"
        )));
    }
    if it.next().is_some() {
        return Some(Err(
            "only one search, GraphQL query or REST request per cell is mapped: split the cell"
                .into(),
        ));
    }
    Some(Ok(if keyword == "SEARCH" {
        WeaviateCell::Search(body.to_string())
    } else {
        WeaviateCell::Aggregate(body.to_string())
    }))
}

/// A Weaviate cell the export runs: one gRPC `SEARCH` or `AGGREGATE`, one
/// GraphQL query or one REST read.
pub(crate) fn weaviate_cell(src: &str) -> Result<WeaviateCell, String> {
    let text = src.trim();
    if let Some(call) = weaviate_call(text) {
        return call;
    }
    let units: Vec<&str> = text
        .split("\n\n")
        .filter(|u| {
            u.lines()
                .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        })
        .collect();
    if units.len() > 1 {
        return Err(
            "only one search, GraphQL query or REST request per cell is mapped: split the cell"
                .into(),
        );
    }
    let Some(first) = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
    else {
        return Err("the cell is empty".into());
    };
    let word: String = first
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if first.starts_with('{')
        || matches!(
            word.as_str(),
            "query" | "mutation" | "subscription" | "fragment"
        )
    {
        if graphql_writes(text) {
            return Err("it's a GraphQL mutation or a subscription: it isn't run from the exported notebook".into());
        }
        return Ok(WeaviateCell::Graphql(text.to_string()));
    }
    let (method, path, body) = http_request(text, Http::Weaviate, "")?;
    if method == "POST"
        && path
            .split('?')
            .next()
            .unwrap_or_default()
            .trim_end_matches('/')
            == "/v1/graphql"
    {
        if let Some(q) = body
            .as_ref()
            .and_then(|b| b.get("query"))
            .and_then(Value::as_str)
        {
            return Ok(WeaviateCell::Graphql(q.to_string()));
        }
    }
    Ok(WeaviateCell::Rest(method, path, body))
}

/// An HTTP console request DBine accepts (Elasticsearch, OpenSearch, Solr,
/// CouchDB, Qdrant, Chroma, Pinecone, Milvus, Weaviate's REST).
fn http_request(
    src: &str,
    flavor: Http,
    database: &str,
) -> Result<(String, String, Option<Value>), String> {
    let lines: Vec<&str> = src
        .lines()
        .filter(|l| !(l.trim_start().starts_with('#') || l.trim_start().starts_with("//")))
        .collect();
    let text = lines.join("\n");
    let text = text.trim();
    if text.is_empty() {
        return Err("the cell is empty".into());
    }
    let first = text.lines().next().unwrap_or("").trim();
    let upper = first.to_ascii_uppercase();
    if matches!(flavor, Http::Elastic | Http::OpenSearch)
        && ["SELECT", "SHOW", "DESCRIBE", "DESC "]
            .iter()
            .any(|k| upper.starts_with(k))
    {
        let path = if flavor == Http::Elastic {
            "/_sql?format=json"
        } else {
            "/_plugins/_sql"
        };
        return Ok((
            "POST".into(),
            path.into(),
            Some(json!({ "query": text.trim_end_matches(';') })),
        ));
    }
    if flavor == Http::Couch && text.starts_with('{') {
        let body: Value = serde_json::from_str(text)
            .map_err(|_| "the Mango query isn't strict JSON (or there are several)".to_string())?;
        return Ok(("POST".into(), format!("/{database}/_find"), Some(body)));
    }
    let mut it = first.splitn(3, char::is_whitespace);
    let method = it.next().unwrap_or("").to_ascii_uppercase();
    let path = it.next().unwrap_or("").to_string();
    if !matches!(
        method.as_str(),
        "GET" | "POST" | "PUT" | "DELETE" | "HEAD" | "PATCH"
    ) || path.is_empty()
    {
        return Err("it isn't a single `METHOD /path` request".into());
    }
    let after_first = it.next().unwrap_or("").to_string();
    let body_text = format!(
        "{after_first}\n{}",
        text.lines().skip(1).collect::<Vec<_>>().join("\n")
    );
    let body_text = body_text.trim();
    let body = if body_text.is_empty() {
        None
    } else {
        Some(serde_json::from_str::<Value>(body_text).map_err(|_| {
            "its body isn't one strict JSON document (or there are several requests)".to_string()
        })?)
    };
    // Qdrant's, Chroma's and Pinecone's consoles add the leading slash: the
    // check reads the path the driver gets.
    let path = if matches!(flavor, Http::Qdrant | Http::Chroma | Http::Pinecone)
        && !path.starts_with('/')
    {
        format!("/{path}")
    } else {
        path
    };
    if flavor == Http::Milvus {
        return Ok((method.clone(), milvus_endpoint(&method, &path)?, body));
    }
    let read = if flavor == Http::Qdrant {
        qdrant_reads(&method, &path)?
    } else if flavor == Http::Chroma {
        chroma_reads(&method, &path)?
    } else if flavor == Http::Pinecone {
        pinecone_reads(&method, &path)?
    } else if flavor == Http::Weaviate {
        weaviate_reads(&method, &path, body.as_ref())?
    } else {
        method == "GET"
            || (method == "POST"
                && [
                    "_search",
                    "_find",
                    "_sql",
                    "_count",
                    "_msearch",
                    "/select",
                    "_all_docs",
                    "_view",
                    "/query",
                    "_explain",
                ]
                .iter()
                .any(|k| path.contains(k)))
    };
    if !read {
        return Err(format!(
            "`{method} {path}` changes data or settings: it isn't run from the exported notebook"
        ));
    }
    let path = if path.starts_with('/') {
        path
    } else if flavor == Http::Couch {
        format!("/{database}/{path}")
    } else {
        format!("/{path}")
    };
    if flavor == Http::Pinecone {
        let (path, body) = pinecone_namespace(&method, path, body, database);
        return Ok((method, path, body));
    }
    Ok((method, path, body))
}

/// A SQL cell as Python: the code, or (commented) why it can't be mapped.
fn query_code(
    kind: Kind,
    client: &str,
    var: &str,
    c: &PyConn,
    source: &str,
    params: &[(String, Value)],
    imports: &mut BTreeSet<&'static str>,
) -> Result<String, String> {
    // The notebook's `{{name}}`: SQLAlchemy binds (`:name`); no other client maps them.
    let names: Vec<String> = params.iter().map(|(n, _)| n.clone()).collect();
    let marked = super::params::mentioned_names(source, &names);
    if !marked.is_empty() && kind != Kind::Sa {
        return Err(format!("the notebook's parameters ({}) are only mapped to SQLAlchemy binds: write their values here", marked.join(", ")));
    }
    let bound_source = super::params::to_named_binds(source, &names);
    let source = bound_source.as_str();
    let lit = py_block(source);
    Ok(match kind {
        Kind::Sa => {
            let names: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
            let used: Vec<&String> = params.iter().map(|(n, _)| n).filter(|n| bind_used(source, n)).collect();
            let sql = py_block(&escape_binds(source, &names));
            if used.is_empty() {
                format!("{var} = pd.read_sql(text({sql}), {client})")
            } else {
                let p: Vec<String> = used.iter().map(|n| format!("{}: {n}", py_lit(n))).collect();
                format!("{var} = pd.read_sql(text({sql}), {client}, params={{{}}})", p.join(", "))
            }
        }
        Kind::Dbapi => format!("{var} = pd.read_sql({lit}, {client})"),
        Kind::DuckDb => format!("{var} = {client}.sql({lit}).df()"),
        Kind::ClickHouse => format!("{var} = {client}.query_df({lit})"),
        Kind::Cassandra => format!("{var} = pd.DataFrame(list({client}.execute({})))", py_block(source.trim().trim_end_matches(';'))),
        Kind::Neo4j => {
            let db = if c.database.is_empty() || c.driver != "neo4j" { "None".to_string() } else { py_lit(&c.database) };
            format!("{var} = {client}.execute_query({lit}, database_={db}, result_transformer_=neo4j.Result.to_df)")
        }
        Kind::Influx1 => format!("{var} = pd.DataFrame(list({client}.query({lit}).get_points()))"),
        Kind::Influx2 => format!("{var} = {client}.query_api().query_data_frame({lit})"),
        Kind::Influx3 => format!("{var} = {client}.query({lit}, language=\"sql\", mode=\"pandas\")"),
        Kind::Redis => format!("{var} = redis_frame({client}, {lit})"),
        Kind::Dynamo => format!("{var} = dynamo_frame({client}, {})", py_block(source.trim().trim_end_matches(';'))),
        Kind::Couchbase => format!("{var} = pd.DataFrame(list({client}.query({lit})))"),
        Kind::Flight => format!("{var} = flight_frame({client}, {lit})"),
        Kind::PowerBi => format!("{var} = dax_frame({client}, {lit})"),
        Kind::Lance => format!("{var} = {}", lance_query(client, c, source)?),
        Kind::Faiss => format!("{var} = {}", faiss_cell(client, source)?),
        Kind::Ahnlich => ahnlich_cell(source, client, var, false)?,
        Kind::AhnlichAi => ahnlich_cell(source, client, var, true)?,
        Kind::Http(Http::Weaviate) => match weaviate_cell(source)? {
            WeaviateCell::Search(r) => {
                imports.insert("import weaviate");
                format!("{var} = weaviate_search({client}, {})", py_block(&r))
            }
            WeaviateCell::Aggregate(r) => {
                imports.insert("import weaviate");
                format!("{var} = weaviate_aggregate({client}, {})", py_block(&r))
            }
            WeaviateCell::Graphql(q) => format!("{var} = weaviate_graphql({client}, {})", py_block(&q)),
            WeaviateCell::Rest(method, path, body) => {
                let body = body.map(|b| format!(", {}", py_value(&b))).unwrap_or_default();
                format!("{var} = weaviate_frame({client}, {}, {}{body})", py_lit(&method), py_lit(&path))
            }
        },
        Kind::Http(Http::HelixDb) => {
            let (path, body) = helixdb_cell(source)?;
            let body = body.map(|b| format!(", {}", py_value(&b))).unwrap_or_default();
            format!("{var} = helixdb_frame({client}, {}{body})", py_lit(&path))
        }
        Kind::Http(flavor) => {
            let (method, path, body) = http_request(source, flavor, &c.database)?;
            let body = body.map(|b| format!(", {}", py_value(&b))).unwrap_or_default();
            if flavor == Http::Milvus {
                return Ok(format!("{var} = milvus_frame({client}, {}{body})", py_lit(&path)));
            }
            let frame = match flavor {
                Http::Qdrant => "qdrant_frame",
                Http::Chroma => "chroma_frame",
                Http::Pinecone => "pinecone_frame",
                _ => "http_frame",
            };
            format!("{var} = {frame}({client}, {}, {}{body})", py_lit(&method), py_lit(&path))
        }
        Kind::Mongo => match mongo_call(source).ok_or("only `db.<collection>.find(…)` and `.aggregate([…])` with strict JSON arguments are mapped")? {
            MongoCall::Find { coll, args, chain } => {
                let a: Vec<String> = args.iter().map(|v| mongo_arg(v, imports)).collect();
                let mut call = format!("{client}[{}].find({})", py_lit(&coll), a.join(", "));
                for (m, v) in chain {
                    match m.as_str() {
                        "sort" => {
                            let pairs: Vec<String> = v.as_object().map(|o| o.iter().map(|(k, d)| format!("({}, {})", py_lit(k), py_value(d))).collect()).unwrap_or_default();
                            let _ = write!(call, ".sort([{}])", pairs.join(", "));
                        }
                        _ => {
                            let _ = write!(call, ".{m}({v})");
                        }
                    }
                }
                format!("{var} = pd.DataFrame(list({call}))")
            }
            MongoCall::Aggregate { coll, pipeline } => format!("{var} = pd.DataFrame(list({client}[{}].aggregate({})))", py_lit(&coll), mongo_arg(&pipeline, imports)),
        },
        Kind::Cosmos => return Err(format!("Cosmos DB queries run on one container: `{client}.get_container_client(\"<container>\").query_items(<query>, enable_cross_partition_query=True)`")),
        Kind::None => return Err(String::new()),
    })
}

/// `:name` is used as a bind parameter in `sql`.
fn bind_used(sql: &str, name: &str) -> bool {
    let all: HashSet<String> = HashSet::new();
    // Escaping everything but `name` changes the text only where it isn't `name`;
    // escaping everything escapes `name` too where it's a bind.
    let only = escape_binds(sql, &HashSet::from([name.to_string()]));
    only != escape_binds(sql, &all)
}

/// A DataFrame SQL cell: DuckDB over the DataFrames above (by name).
fn dataframe_code(
    c: &NotebookCell,
    var: &str,
    renamed: &HashMap<String, String>,
    known: &[String],
) -> String {
    let mut lines = Vec::new();
    for r in local::references(&c.source, known) {
        if let Some(v) = renamed.get(&r.to_ascii_lowercase()) {
            lines.push(format!("duckdb.register({}, {v})", py_lit(&r)));
        }
    }
    lines.push(format!("{var} = duckdb.sql({}).df()", py_block(&c.source)));
    lines.join("\n")
}

/// A chart of the stored settings as a pandas plot, when it's a plain one.
fn chart_code(chart: &Value, var: &str) -> Vec<String> {
    let list: Vec<&Value> = match chart.get("charts").and_then(Value::as_array) {
        Some(a) => a.iter().collect(),
        None if chart.get("type").is_some() => vec![chart],
        None => vec![],
    };
    let mut out = Vec::new();
    for ch in list {
        let kind = ch.get("type").and_then(Value::as_str).unwrap_or("");
        let x = ch.get("x").and_then(Value::as_str).unwrap_or("");
        let ys: Vec<&str> = ch
            .get("y")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let split = ch
            .get("split")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let agg = ch.get("agg").and_then(Value::as_str).unwrap_or("none");
        let title = ch.get("title").and_then(Value::as_str).unwrap_or("");
        let pkind = match kind {
            "bar" => "bar",
            "hbar" => "barh",
            "line" => "line",
            "area" => "area",
            "scatter" => "scatter",
            "pie" => "pie",
            _ => continue,
        };
        if x.is_empty() || ys.is_empty() || split.is_some() {
            continue;
        }
        let title_arg = if title.is_empty() {
            String::new()
        } else {
            format!(", title={}", py_lit(title))
        };
        let ylist = format!(
            "[{}]",
            ys.iter().map(|y| py_lit(y)).collect::<Vec<_>>().join(", ")
        );
        let code = if pkind == "scatter" {
            format!(
                "{var}.plot(kind=\"scatter\", x={}, y={}{title_arg})",
                py_lit(x),
                py_lit(ys[0])
            )
        } else {
            let method = match agg {
                "none" => None,
                "sum" => Some("sum"),
                "avg" => Some("mean"),
                "count" => Some("count"),
                "min" => Some("min"),
                "max" => Some("max"),
                _ => continue,
            };
            let sort = match ch.get("sort").and_then(Value::as_str) {
                Some("value") => format!(".sort_values({}, ascending=False)", py_lit(ys[0])),
                Some("label") => ".sort_index()".into(),
                _ => String::new(),
            };
            let frame = match method {
                None => format!("{var}.set_index({})[{ylist}]", py_lit(x)),
                Some(m) => format!("{var}.groupby({})[{ylist}].{m}(){sort}", py_lit(x)),
            };
            if pkind == "pie" {
                format!(
                    "{frame}.plot(kind=\"pie\", y={}, legend=False{title_arg})",
                    py_lit(ys[0])
                )
            } else {
                format!("{frame}.plot(kind={}{title_arg})", py_lit(pkind))
            }
        };
        out.push(code);
    }
    out
}

// ---------------------------------------------------------------------------
// The notebook.

/// How to export.
#[derive(Debug, Clone, Default)]
pub struct PyExport {
    /// Each cell's stored preview as its output ("Incluir vistas previas").
    pub previews: bool,
    pub limits: PreviewLimits,
    /// The notebook's parameters (name, default), papermill-style: a first
    /// cell tagged `parameters`, bound in the SQLAlchemy cells as `:name`.
    pub parameters: Vec<(String, Value)>,
    /// The DuckDB extension repository set in DBine (Settings › General):
    /// the DataFrame SQL cells' DuckDB installs its extensions from there
    /// too. `None`: DuckDB's own.
    pub extension_repository: Option<String>,
}

/// The notebook's parameters (name, default; null without one), for
/// [`PyExport::parameters`]: the cells' `{{name}}` become `:name` binds. A
/// credential's or a connection's details default is never written, as in
/// the notebook's own file ([`super::params::parameters_json`]).
pub fn parameters(nb: &Notebook) -> Vec<(String, Value)> {
    nb.parameters
        .iter()
        .map(|p| {
            let default = if super::params::sensitive_default(p) {
                None
            } else {
                p.default.clone()
            };
            (p.name.clone(), default.unwrap_or(Value::Null))
        })
        .collect()
}

/// A line of the `parameters` cell: a credential without a value says
/// where to take it from.
fn parameter_line(name: &str, v: &Value) -> String {
    let line = format!("{name} = {}", py_value(v));
    if v.is_null() && super::params::secret_name(name) {
        format!("{line}  # a credential: DBine doesn't write it; set it from an environment variable, os.environ[{}]", py_lit(&name.to_uppercase()))
    } else {
        line
    }
}

fn empty_target(t: Option<&NotebookTarget>) -> bool {
    t.is_none_or(|t| {
        !t.results
            && t.connection.as_deref().unwrap_or("").is_empty()
            && t.environment.as_deref().unwrap_or("").is_empty()
    })
}

/// The cell runs on DataFrames (its own target, else the notebook's).
fn is_dataframe_sql(c: &NotebookCell, nb: &Notebook) -> bool {
    let t = if !empty_target(c.target.as_ref()) {
        c.target.as_ref()
    } else {
        nb.target.as_ref()
    };
    t.is_some_and(|t| t.results)
}

fn stored_target_name(c: &NotebookCell, nb: &Notebook) -> Option<String> {
    let t = if !empty_target(c.target.as_ref()) {
        c.target.as_ref()
    } else {
        nb.target.as_ref()
    }?;
    t.environment
        .clone()
        .filter(|e| !e.is_empty())
        .or_else(|| t.connection.clone())
        .filter(|n| !n.is_empty())
}

struct Cells {
    out: Vec<Value>,
    ids: HashSet<String>,
}

impl Cells {
    fn id(&mut self, want: &str) -> String {
        let ok = !want.is_empty()
            && want.len() <= 64
            && want
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let mut id = if ok {
            want.to_string()
        } else {
            format!("cell-{}", self.out.len() + 1)
        };
        let mut n = 2;
        while self.ids.contains(&id) {
            id = format!("cell-{}-{n}", self.out.len() + 1);
            n += 1;
        }
        self.ids.insert(id.clone());
        id
    }

    fn markdown(&mut self, want: &str, source: &str, attachments: Option<&Value>) {
        let id = self.id(want);
        let mut cell = json!({ "cell_type": "markdown", "id": id, "metadata": {}, "source": super::lines(source.trim_end()) });
        if let Some(a) = attachments.filter(|a| a.is_object()) {
            cell["attachments"] = a.clone();
        }
        self.out.push(cell);
    }

    fn code(
        &mut self,
        want: &str,
        source: &str,
        metadata: Value,
        outputs: Vec<Value>,
        execution_count: Option<u32>,
    ) {
        let id = self.id(want);
        self.out.push(json!({
            "cell_type": "code",
            "id": id,
            "metadata": metadata,
            "execution_count": execution_count,
            "outputs": outputs,
            "source": super::lines(source.trim_end()),
        }));
    }
}

/// The stored preview of a cell as Jupyter outputs (no DBine metadata).
fn preview_outputs(c: &NotebookCell, nb: &Notebook, opts: &PyExport) -> (Vec<Value>, Option<u32>) {
    let Some(r) = c.result.as_ref().filter(|_| opts.previews) else {
        return (Vec::new(), None);
    };
    let keep = nb.save_results && c.keep_result;
    let p = preview(r, keep, opts.limits, c.execution_count);
    let mut outs = result_outputs(&p, r, keep, c.execution_count);
    for o in &mut outs {
        if let Some(m) = o.get_mut("metadata") {
            *m = json!({});
        }
    }
    (outs, c.execution_count)
}

fn notebook_title(nb: &Notebook) -> String {
    nb.cells
        .iter()
        .filter(|c| c.kind == CellKind::Markdown)
        .flat_map(|c| c.source.lines())
        .find_map(|l| {
            l.trim_start()
                .strip_prefix('#')
                .map(|h| h.trim_start_matches('#').trim().to_string())
        })
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Notebook".into())
}

/// The notebook as a Python notebook (nbformat 4.5 JSON). `conns`: each SQL
/// cell's connection by cell id (the UI resolves the targets); a cell
/// without one is exported commented.
pub fn to_value(nb: &Notebook, conns: &HashMap<String, PyConn>, opts: &PyExport) -> Value {
    // Variables: each SQL cell's DataFrame, then each connection's client.
    let mut used: HashSet<String> = RESERVED_NAMES.iter().map(|s| s.to_string()).collect();
    let mut cell_var: HashMap<String, String> = HashMap::new();
    let mut renamed: HashMap<String, String> = HashMap::new();
    let mut known: Vec<String> = Vec::new();
    let mut sql_n = 0;
    for p in &opts.parameters {
        used.insert(p.0.clone());
    }
    for c in nb.cells.iter().filter(|c| c.kind == CellKind::Sql) {
        sql_n += 1;
        let name = c
            .name
            .clone()
            .filter(|n| local::valid_name(n))
            .unwrap_or_else(|| format!("c{sql_n}"));
        let mut var = name.clone();
        if PY_KEYWORDS.contains(&var.as_str()) || used.contains(&var) {
            var = format!("{name}_df");
            let mut n = 2;
            while used.contains(&var) {
                var = format!("{name}_df{n}");
                n += 1;
            }
            renamed.insert(name.to_ascii_lowercase(), var.clone());
        }
        used.insert(var.clone());
        known.push(name);
        cell_var.insert(c.id.clone(), var);
    }

    // Connections, in the order the cells use them.
    let mut order: Vec<&PyConn> = Vec::new();
    for c in &nb.cells {
        if c.kind == CellKind::Sql && !is_dataframe_sql(c, nb) {
            if let Some(pc) = conns.get(&c.id) {
                if !order.iter().any(|o| o.key == pc.key) {
                    order.push(pc);
                }
            }
        }
    }
    let mut client_var: HashMap<String, (String, Kind)> = HashMap::new();
    let mut setups: Vec<(&PyConn, String, Setup)> = Vec::new();
    for pc in &order {
        let several_dbs = order.iter().filter(|o| o.name == pc.name).count() > 1;
        let probe = setup_for(pc, "_");
        let prefix = match probe.kind {
            Kind::Sa => "engine",
            Kind::Dbapi => "odbc",
            Kind::DuckDb => "duck",
            Kind::Mongo => "mongo",
            Kind::Redis => "rds",
            Kind::Cassandra => "cql",
            Kind::Neo4j => "graph",
            Kind::ClickHouse => "ch",
            Kind::Influx1 | Kind::Influx2 | Kind::Influx3 => "influx",
            Kind::Http(_) => "http",
            Kind::Dynamo => "dynamo",
            Kind::Couchbase => "cb",
            Kind::Flight => "flight",
            Kind::PowerBi => "pbi",
            Kind::Lance => "lance",
            Kind::Faiss => "faiss",
            Kind::Ahnlich | Kind::AhnlichAi => "ahnlich",
            Kind::Cosmos => "cosmos",
            Kind::None => "conn",
        };
        let base = if several_dbs && !pc.database.is_empty() {
            format!("{prefix}_{}_{}", slug(&pc.name), slug(&pc.database))
        } else {
            format!("{prefix}_{}", slug(&pc.name))
        };
        let mut var = base.clone();
        let mut n = 2;
        while used.contains(&var) {
            var = format!("{base}_{n}");
            n += 1;
        }
        used.insert(var.clone());
        let setup = setup_for(pc, &var);
        client_var.insert(pc.key.clone(), (var.clone(), setup.kind));
        setups.push((pc, var, setup));
    }

    // Every cell's code first: what it uses decides the imports and packages.
    let mut imports: BTreeSet<&'static str> = BTreeSet::from(["import pandas as pd"]);
    let mut packages: Vec<&'static str> = vec!["pandas"];
    let mut helpers: Vec<&'static str> = Vec::new();
    let mut duck_ext: BTreeSet<&'static str> = BTreeSet::new();
    let mut dataframe_sql = false;
    let mut charts = false;
    let mut notes: Vec<String> = Vec::new();
    let mut needs_duckdb_15 = false;
    let mut body = Cells {
        out: Vec::new(),
        ids: HashSet::new(),
    };
    let mut setup_cells = Cells {
        out: Vec::new(),
        ids: HashSet::new(),
    };
    for c in &nb.cells {
        match c.kind {
            CellKind::Markdown => {
                let att = c.raw.as_ref().and_then(|r| r.get("attachments"));
                body.markdown(&c.id, &c.source, att);
            }
            CellKind::Foreign => {
                let lang = c.language.as_deref().unwrap_or("");
                if lang.eq_ignore_ascii_case("python") {
                    body.code(&c.id, &c.source, json!({}), Vec::new(), None);
                } else {
                    let label = if lang.is_empty() {
                        "A cell of the original notebook".to_string()
                    } else {
                        format!("A {lang} cell of the original notebook")
                    };
                    body.code(
                        &c.id,
                        &format!(
                            "{}\n{}",
                            comment_line(&format!("{label}: kept as a comment.")),
                            commented(&c.source)
                        ),
                        json!({}),
                        Vec::new(),
                        None,
                    );
                }
            }
            CellKind::Sql => {
                let var = cell_var.get(&c.id).cloned().unwrap_or_else(|| "df".into());
                let (outputs, count) = preview_outputs(c, nb, opts);
                let mut working = false;
                let code = if is_dataframe_sql(c, nb) {
                    dataframe_sql = true;
                    imports.insert("import duckdb");
                    if !packages.contains(&"duckdb") {
                        packages.push("duckdb");
                    }
                    let l = c.source.to_ascii_lowercase();
                    if l.contains("st_read") {
                        duck_ext.insert("spatial");
                    }
                    if l.contains("read_xlsx") {
                        duck_ext.insert("excel");
                    }
                    if l.contains("sqlite_scan") {
                        duck_ext.insert("sqlite");
                    }
                    if l.contains("read_duckdb") {
                        needs_duckdb_15 = true;
                    }
                    working = true;
                    format!("{}\n{var}", dataframe_code(c, &var, &renamed, &known))
                } else {
                    match conns
                        .get(&c.id)
                        .and_then(|pc| client_var.get(&pc.key).map(|cv| (pc, cv)))
                    {
                        None => {
                            let name = stored_target_name(c, nb).unwrap_or_else(|| "(none)".into());
                            format!(
                                "{}\n{}\n{}",
                                comment_line(&format!("TODO: this cell runs on «{name}», which isn't set up in DBine on this computer: connect it there and export again.")),
                                comment_line(&format!("{var} = …")),
                                commented(&c.source)
                            )
                        }
                        Some((pc, (client, kind))) => match query_code(
                            *kind,
                            client,
                            &var,
                            pc,
                            &c.source,
                            &opts.parameters,
                            &mut imports,
                        ) {
                            Ok(code) => {
                                working = true;
                                format!("{code}\n{var}")
                            }
                            Err(why) => {
                                let why = if why.is_empty() {
                                    setups
                                        .iter()
                                        .find(|(p, _, _)| p.key == pc.key)
                                        .and_then(|(_, _, s)| s.reason.clone())
                                        .unwrap_or_default()
                                } else {
                                    why
                                };
                                format!(
                                    "{}\n{}\n{}",
                                    comment_line(&format!(
                                        "TODO: not exported as Python ({}): {why}.",
                                        pc.name
                                    )),
                                    comment_line(&format!("{var} = …")),
                                    commented(&c.source)
                                )
                            }
                        },
                    }
                };
                body.code(&c.id, &code, json!({}), outputs, count);
                if working {
                    if let Some(chart) = &c.chart {
                        let plots = chart_code(chart, &var);
                        if !plots.is_empty() {
                            charts = true;
                            body.code("", &plots.join("\n"), json!({}), Vec::new(), None);
                        }
                    }
                }
            }
            // A write cell: a commented `df.to_sql(…)` with a warning, never
            // executable by default (it would write to the database).
            CellKind::Write => {
                let w = c.write.clone().unwrap_or_default();
                let src = w
                    .source
                    .as_deref()
                    .and_then(|n| {
                        nb.cells.iter().find(|x| {
                            x.kind == CellKind::Sql
                                && x.name.as_deref().is_some_and(|m| m.eq_ignore_ascii_case(n))
                        })
                    })
                    .and_then(|x| cell_var.get(&x.id).cloned())
                    .unwrap_or_else(|| "df".into());
                let table = w.table.clone().unwrap_or_default();
                let schema = w
                    .schema
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(", schema={s:?}"))
                    .unwrap_or_default();
                let (if_exists, note) = match w.mode {
                    dbine_driver::WriteMode::Insert => ("append", None),
                    dbine_driver::WriteMode::Replace => ("append", Some("DBine's «replace» deletes the table's rows first (pandas' if_exists=\"replace\" would drop the table): run a DELETE before it.")),
                    dbine_driver::WriteMode::Update
                    | dbine_driver::WriteMode::Upsert
                    | dbine_driver::WriteMode::InsertNew => {
                        ("append", Some("DBine updates by key here; pandas' to_sql only appends: write to a staging table and merge it with SQL."))
                    }
                };
                let mut lines = vec![comment_line(&format!(
                    "A DBine write cell: it writes «{}» into «{}». Not run in this export: uncomment it only if you mean to write.",
                    w.source.as_deref().unwrap_or("?"),
                    [w.schema.clone(), w.table.clone()].into_iter().flatten().collect::<Vec<_>>().join(".")
                ))];
                if let Some(n) = note {
                    lines.push(comment_line(n));
                }
                lines.push(commented(&format!(
                    "{src}.to_sql({table:?}, engine{schema}, if_exists={if_exists:?}, index=False)"
                )));
                body.code(&c.id, &lines.join("\n"), json!({}), Vec::new(), None);
                notes.push(format!("A write cell into «{table}» is exported as a comment: it doesn't write unless you uncomment it."));
            }
        }
    }

    let mut env: Vec<(String, String)> = Vec::new();
    let mut setup_code: Vec<String> = Vec::new();
    for (pc, _var, s) in &setups {
        for i in &s.imports {
            imports.insert(i);
        }
        for p in &s.packages {
            if !packages.contains(p) {
                packages.push(p);
            }
        }
        for h in &s.helpers {
            if !helpers.contains(h) {
                helpers.push(h);
            }
        }
        for e in &s.env {
            if !env.iter().any(|(n, _)| *n == e.0) {
                env.push(e.clone());
            }
        }
        notes.extend(s.notes.iter().cloned());
        setup_code.push(comment_line(&format!(
            "«{}»{}",
            pc.name,
            if pc.database.is_empty() {
                String::new()
            } else {
                format!(" › {}", pc.database)
            }
        )));
        match s.kind {
            Kind::None => {
                setup_code.push(comment_line(&format!(
                    "Not exported: {}.",
                    s.reason.as_deref().unwrap_or("")
                )));
                notes.push(format!(
                    "«{}»: its cells are exported as comments ({}).",
                    pc.name,
                    s.reason.as_deref().unwrap_or("")
                ));
            }
            _ => setup_code.extend(s.code.iter().cloned()),
        }
        setup_code.push(String::new());
    }
    if setups.iter().any(|(_, _, s)| s.kind == Kind::Sa) {
        packages.insert(1, "sqlalchemy");
    }
    // Weaviate's SEARCH and AGGREGATE cells: its official client, over gRPC.
    if imports.contains("import weaviate") {
        imports.insert("import struct");
        imports.insert("from google.protobuf import json_format");
        packages.push("weaviate-client");
        helpers.push(WEAVIATE_GRPC_HELPER);
    }
    if charts {
        packages.push("matplotlib");
    }
    // DBine's extension repository, before any INSTALL (and DuckDB's
    // automatic ones) of the DataFrame SQL cells' DuckDB.
    if let Some((repo, sql)) = opts
        .extension_repository
        .as_deref()
        .filter(|_| dataframe_sql)
        .and_then(|r| Some((r, crate::local_duckdb::extension_repository_sql(r).ok()?)))
    {
        setup_code.push(format!("duckdb.sql({})", py_lit(&sql)));
        notes.push(format!(
            "DuckDB installs its extensions from `{repo}` (DBine's DuckDB extension repository); remove that line of the setup cell to use DuckDB's own."
        ));
    }
    for ext in &duck_ext {
        setup_code.push(format!("duckdb.sql(\"INSTALL {ext}; LOAD {ext}\")"));
    }

    // The instructions.
    let title = notebook_title(nb);
    let mut intro = format!(
        "# {title} (Python)\n\nExported from DBine. Each query cell reads its result into a pandas DataFrame named after the cell; \
         each DataFrame SQL cell runs on DuckDB over those DataFrames (by name) and the files it reads.\n\n**Before running it**\n\n1. Install the packages:\n\n   ```\n   pip install {}\n   ```\n",
        packages.iter().map(|p| if p.contains('[') { format!("\"{p}\"") } else { p.to_string() }).collect::<Vec<_>>().join(" ")
    );
    if needs_duckdb_15 {
        intro.push_str("\n   `read_duckdb` needs DuckDB 1.5 or later.\n");
    }
    if env.is_empty() {
        intro.push_str("\n2. No passwords are needed.\n");
    } else {
        intro.push_str("\n2. Set these environment variables (DBine never writes passwords or tokens into the file):\n\n");
        for (n, d) in &env {
            let _ = writeln!(intro, "   - `{n}`: {d}");
        }
    }
    if !duck_ext.is_empty()
        || nb
            .cells
            .iter()
            .any(|c| c.kind == CellKind::Sql && is_dataframe_sql(c, nb))
    {
        intro.push_str("\nRelative paths in `read_csv` and the other readers are read from the folder the notebook runs in (DBine reads them from the notebook's folder): keep this notebook where the original is.\n");
    }
    if !notes.is_empty() {
        intro.push_str("\n**Notes**\n\n");
        for n in &notes {
            let _ = writeln!(intro, "- {n}");
        }
    }
    setup_cells.markdown("dbine-python-setup-notes", &intro, None);
    if !opts.parameters.is_empty() {
        let lines: Vec<String> = opts
            .parameters
            .iter()
            .map(|(n, v)| parameter_line(n, v))
            .collect();
        setup_cells.code(
            "dbine-python-parameters",
            &lines.join("\n"),
            json!({ "tags": ["parameters"] }),
            Vec::new(),
            None,
        );
    }
    let mut first = imports
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    first.push_str("\n\n");
    for h in &helpers {
        first.push_str(h);
        first.push_str("\n\n\n");
    }
    first.push_str(&setup_code.join("\n"));
    setup_cells.code(
        "dbine-python-setup",
        first.trim_end(),
        json!({}),
        Vec::new(),
        None,
    );

    // Body ids mustn't clash with the setup cells'.
    let mut cells = setup_cells.out;
    let taken: HashSet<String> = cells
        .iter()
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();
    for (i, mut c) in body.out.into_iter().enumerate() {
        if c["id"].as_str().is_some_and(|id| taken.contains(id)) {
            c["id"] = json!(format!("cell-body-{}", i + 1));
        }
        cells.push(c);
    }
    let mut meta = Map::new();
    meta.insert(
        "kernelspec".into(),
        json!({ "name": "python3", "display_name": "Python 3", "language": "python" }),
    );
    meta.insert("language_info".into(), json!({ "name": "python" }));
    json!({ "cells": cells, "metadata": meta, "nbformat": 4, "nbformat_minor": 5 })
}

/// [`to_value`] as `.ipynb` text (1-space indent like Jupyter).
pub fn python(nb: &Notebook, conns: &HashMap<String, PyConn>, opts: &PyExport) -> String {
    use serde::Serialize;
    let v = to_value(nb, conns, opts);
    let mut buf = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(
        &mut buf,
        serde_json::ser::PrettyFormatter::with_indent(b" "),
    );
    let _ = v.serialize(&mut ser);
    let mut s = String::from_utf8(buf).unwrap_or_default();
    s.push('\n');
    s
}

/// Every driver's mapping, for the docs and the parity test: (driver id,
/// "working" or the reason its cells are commented).
#[cfg(test)]
pub fn mapping_of(c: &PyConn) -> (String, Option<String>) {
    let s = setup_for(c, "x");
    if s.kind == Kind::Sa {
        let driver = s
            .code
            .get(2)
            .map(|l| l.trim().trim_end_matches(',').trim_matches('"').to_string())
            .unwrap_or_default();
        return (
            format!("sqlalchemy {driver} ({})", s.packages.join(", ")),
            s.reason,
        );
    }
    let what = match s.kind {
        Kind::Sa => "sqlalchemy",
        Kind::Dbapi => "pyodbc",
        Kind::DuckDb => "duckdb",
        Kind::ClickHouse => "clickhouse-connect",
        Kind::Mongo => "pymongo",
        Kind::Redis => "redis",
        Kind::Cassandra => "cassandra-driver",
        Kind::Neo4j => "neo4j",
        Kind::Influx1 => "influxdb",
        Kind::Influx2 => "influxdb-client",
        Kind::Influx3 => "influxdb3-python",
        Kind::Http(_) => "requests",
        Kind::Dynamo => "boto3",
        Kind::Couchbase => "couchbase",
        Kind::Flight => "adbc-driver-flightsql",
        Kind::PowerBi => "requests + azure-identity",
        Kind::Lance => "lancedb + duckdb",
        Kind::Faiss => "faiss-cpu",
        Kind::Ahnlich | Kind::AhnlichAi => "ahnlich-client-py",
        Kind::Cosmos => "azure-cosmos (commented cells)",
        Kind::None => "none",
    };
    (what.to_string(), s.reason)
}

#[cfg(test)]
#[path = "python_tests.rs"]
mod tests;
