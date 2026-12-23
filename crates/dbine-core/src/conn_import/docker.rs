//! Databases running in local containers: what `docker inspect` (or the
//! same command of a runtime that speaks Docker's CLI: Colima, OrbStack,
//! Podman…) says about the running ones, turned into connections.
//!
//! Only running containers with a port published on the host that maps to a
//! database port are offered. The engine comes from the image (and, for an
//! image nothing here knows, from a well-known database port alone); the
//! login from the variables the image documents (`POSTGRES_PASSWORD`,
//! `MYSQL_ROOT_PASSWORD`, `NEO4J_AUTH`…). Running the CLI is the caller's
//! job: this module only reads its JSON, so it's tested with recorded
//! output.
//!
//! The values of the containers' variables are secrets: they go into the
//! candidate's config (and from there to the keychain), never into a name,
//! a note or a log.

use super::{Candidate, Found};
use dbine_driver::{ConnectionConfig, Field, TlsLevel, TlsRole};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

/// The folder imported containers go into.
pub const FOLDER: &str = "Docker";

/// One running container, as `docker inspect` describes it.
#[derive(Debug, Clone, Default)]
pub struct Container {
    pub name: String,
    /// The image as the container was created from it (`postgres:16`,
    /// `gvenzl/oracle-free:23-slim`), or an image id.
    pub image: String,
    pub running: bool,
    pub env: HashMap<String, String>,
    /// Entrypoint and command, for options given as flags
    /// (`redis-server --requirepass …`).
    pub args: Vec<String>,
    /// Published ports: container port → host bindings.
    pub ports: Vec<Published>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub container_port: u16,
    pub host_ip: String,
    pub host_port: u16,
}

/// Read `docker inspect`'s JSON (an array of containers). Podman's has the
/// same shape for what is read here.
pub fn parse_inspect(json: &str) -> Vec<Container> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    items.iter().map(container).collect()
}

fn container(v: &Value) -> Container {
    let s = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or("");
    let strings = |p: &str| -> Vec<String> {
        match v.pointer(p) {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        }
    };
    let env = strings("/Config/Env")
        .into_iter()
        .filter_map(|kv| {
            kv.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect();
    let mut args = strings("/Config/Entrypoint");
    args.extend(strings("/Config/Cmd"));
    let mut ports = Vec::new();
    if let Some(Value::Object(map)) = v.pointer("/NetworkSettings/Ports") {
        for (spec, bindings) in map {
            // `5432/tcp`; UDP ports are no database's.
            let (port, proto) = spec.split_once('/').unwrap_or((spec, "tcp"));
            let Ok(container_port) = port.parse::<u16>() else {
                continue;
            };
            if proto != "tcp" {
                continue;
            }
            for b in bindings.as_array().into_iter().flatten() {
                let host_port = b
                    .get("HostPort")
                    .and_then(Value::as_str)
                    .and_then(|p| p.parse::<u16>().ok())
                    .unwrap_or(0);
                if host_port == 0 {
                    continue;
                }
                ports.push(Published {
                    container_port,
                    host_ip: b
                        .get("HostIp")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    host_port,
                });
            }
        }
    }
    let image = match s("/Config/Image") {
        "" => s("/ImageName").to_string(),
        i => i.to_string(),
    };
    Container {
        name: s("/Name").trim_start_matches('/').to_string(),
        image,
        running: v
            .pointer("/State/Running")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        env,
        args,
        ports,
    }
}

/// An image reference split: `docker.io/library/postgres:16@sha256:…` →
/// repository `postgres`, tag `16`. The registry and Docker Hub's
/// `library/` don't take part in recognizing the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub repo: String,
    pub tag: String,
}

impl Image {
    pub fn parse(reference: &str) -> Image {
        let r = reference.trim().to_ascii_lowercase();
        let r = r.split('@').next().unwrap_or("");
        // An image id (`sha256:…`, or the short hex one) says nothing.
        let hex = |s: &str| s.len() >= 12 && s.chars().all(|c| c.is_ascii_hexdigit());
        if r.starts_with("sha256:") || hex(r) {
            return Image {
                repo: String::new(),
                tag: String::new(),
            };
        }
        let (path, tag) = match r.rsplit_once(':') {
            Some((p, t)) if !t.contains('/') => (p, t),
            _ => (r, ""),
        };
        let mut parts: Vec<&str> = path.split('/').collect();
        if parts.len() > 1
            && (parts[0].contains('.') || parts[0].contains(':') || parts[0] == "localhost")
        {
            parts.remove(0);
        }
        if parts.len() > 1 && parts[0] == "library" {
            parts.remove(0);
        }
        Image {
            repo: parts.join("/"),
            tag: tag.to_string(),
        }
    }

    /// The image's own name, without its owner (`postgis` of `postgis/postgis`).
    fn name(&self) -> &str {
        self.repo.rsplit('/').next().unwrap_or("")
    }

    /// `needle` names it: `=x` is the image's own name exactly, anything
    /// else a part of the repository.
    fn is(&self, needle: &str) -> bool {
        match needle.strip_prefix('=') {
            Some(exact) => self.name() == exact,
            None => !self.repo.is_empty() && self.repo.contains(needle),
        }
    }
}

/// An engine DBine recognizes in a container: the images that run it and
/// the ports it listens on inside the container (the first published one
/// is used).
pub struct Rule {
    pub driver: &'static str,
    pub images: &'static [&'static str],
    pub ports: &'static [u16],
    /// A further condition on the image (a version that is another driver).
    pub when: fn(&Image) -> bool,
}

fn always(_: &Image) -> bool {
    true
}

const fn rule(
    driver: &'static str,
    images: &'static [&'static str],
    ports: &'static [u16],
) -> Rule {
    Rule {
        driver,
        images,
        ports,
        when: always,
    }
}

fn influx3(i: &Image) -> bool {
    i.repo.contains("influxdb3") || i.tag.starts_with('3')
}

fn influx1(i: &Image) -> bool {
    !influx3(i) && (i.tag == "1" || i.tag.starts_with("1."))
}

/// The engines, the most specific first: an image is the first rule that
/// names it and has one of its ports published. The ports are the
/// engine's own inside the container, so an image's admin console or
/// exporter (another port) is never taken for the database.
pub const RULES: &[Rule] = &[
    // PostgreSQL and the engines on its protocol.
    rule("timescaledb", &["timescale"], &[5432]),
    rule("cockroachdb", &["cockroach"], &[26257]),
    rule("yugabytedb", &["yugabyte"], &[5433]),
    rule("materialize", &["materialize"], &[6875]),
    rule("risingwave", &["risingwave"], &[4566]),
    rule("cratedb", &["=crate", "cratedb"], &[5432]),
    rule("opengauss", &["opengauss"], &[5432]),
    rule("greenplum", &["greenplum"], &[5432]),
    rule(
        "postgres",
        &[
            "postgres",
            "postgis",
            "pgvector",
            "pgvecto",
            "paradedb",
            "citus",
            "alloydbomni",
            "apache/age",
        ],
        &[5432],
    ),
    // Before MySQL: Percona also ships a MongoDB.
    rule("ferretdb", &["ferretdb"], &[27017]),
    rule("mongodb", &["mongo"], &[27017]),
    // MySQL and its protocol.
    rule("mariadb", &["mariadb"], &[3306]),
    rule("tidb", &["tidb"], &[4000]),
    rule("singlestore", &["singlestore", "memsql"], &[3306]),
    rule("starrocks", &["starrocks"], &[9030]),
    rule("doris", &["doris"], &[9030]),
    rule("oceanbase", &["oceanbase"], &[2881]),
    rule("databend", &["databend"], &[3307]),
    rule("manticore", &["manticore"], &[9306]),
    rule("greptimedb", &["greptime"], &[4002]),
    rule("mysql", &["mysql", "percona"], &[3306]),
    // SQL Server.
    rule("babelfish", &["babelfish"], &[1433]),
    rule(
        "sqlserver",
        &["mssql", "azure-sql-edge", "sqlserver"],
        &[1433],
    ),
    // Oracle's own registry: `container-registry.oracle.com/database/free`.
    rule(
        "oracle",
        &[
            "oracle",
            "database/free",
            "database/express",
            "database/enterprise",
        ],
        &[1521],
    ),
    // Key-value.
    rule("valkey", &["valkey"], &[6379]),
    rule("dragonfly", &["dragonfly"], &[6379]),
    rule("redis", &["redis", "keydb", "garnet"], &[6379]),
    rule("etcd", &["etcd"], &[2379]),
    // Analytical.
    rule("clickhouse", &["clickhouse"], &[8123]),
    rule("trino", &["trino"], &[8080]),
    rule("starburst", &["starburst"], &[8080]),
    rule("presto", &["presto"], &[8080]),
    rule("dremio", &["dremio"], &[9047]),
    rule("drill", &["drill"], &[8047]),
    rule(
        "hana",
        &["hanaexpress", "hana"],
        &[39017, 39041, 39013, 30015],
    ),
    rule("db2", &["db2"], &[50000]),
    rule("monetdb", &["monetdb"], &[50000]),
    rule("exasol", &["exasol"], &[8563]),
    rule("vertica", &["vertica"], &[5433]),
    rule("firebird", &["firebird"], &[3050]),
    rule("informix", &["informix"], &[9088]),
    rule("ignite3", &["ignite3"], &[10800]),
    rule("ignite", &["ignite"], &[10800]),
    rule("iris", &["iris"], &[1972]),
    rule("cubrid", &["cubrid"], &[33000]),
    rule("mimer", &["mimer"], &[1360]),
    rule("altibase", &["altibase"], &[20300]),
    rule("heavydb", &["heavyai", "heavydb", "omnisci"], &[6274]),
    rule("kyuubi", &["kyuubi"], &[10009]),
    rule("impala", &["impala"], &[21050]),
    rule("hive", &["=hive"], &[10000]),
    rule("virtuoso", &["virtuoso"], &[1111]),
    rule("machbase", &["machbase"], &[5656]),
    rule("ksqldb", &["ksqldb"], &[8088]),
    // Wide column.
    rule("scylladb", &["scylla"], &[9042]),
    rule("cassandra", &["cassandra", "dse-server"], &[9042]),
    // Search.
    rule("opensearch", &["opensearch"], &[9200]),
    rule("opendistro", &["opendistro"], &[9200]),
    rule("elasticsearch", &["elasticsearch"], &[9200]),
    rule("solr", &["solr"], &[8983]),
    // Graph and document.
    rule("memgraph", &["memgraph"], &[7687]),
    rule("neo4j", &["neo4j"], &[7687]),
    rule("orientdb", &["orientdb"], &[2480]),
    rule("couchdb", &["couchdb"], &[5984]),
    rule("couchbase", &["couchbase"], &[8093]),
    rule("cosmosdb", &["cosmosdb", "cosmos-emulator"], &[8081]),
    rule("dynamodb", &["dynamodb"], &[8000]),
    // Time series.
    Rule {
        driver: "influxdb3",
        images: &["influxdb"],
        ports: &[8181],
        when: influx3,
    },
    Rule {
        driver: "influxdb1",
        images: &["influxdb"],
        ports: &[8086],
        when: influx1,
    },
    rule("influxdb", &["influxdb"], &[8086]),
    rule("iotdb", &["iotdb"], &[18080]),
    rule("tdengine", &["tdengine"], &[6041]),
    // Vector.
    rule("qdrant", &["qdrant"], &[6333]),
    rule("milvus", &["milvus"], &[19530]),
    rule("weaviate", &["weaviate"], &[8080]),
    rule("chroma", &["chroma"], &[8000]),
    rule("ahnlich-ai", &["ahnlich-ai"], &[1370]),
    rule("ahnlich", &["ahnlich"], &[1369]),
    rule("libsql", &["libsql"], &[8080]),
];

/// For an image nothing above knows (a custom one, an image id): the ports
/// that are one engine's alone.
const BY_PORT: &[(u16, &str)] = &[
    (5432, "postgres"),
    (3306, "mysql"),
    (1433, "sqlserver"),
    (1521, "oracle"),
    (27017, "mongodb"),
    (6379, "redis"),
    (9042, "cassandra"),
    (7687, "neo4j"),
    (5984, "couchdb"),
    (26257, "cockroachdb"),
    (8123, "clickhouse"),
    (9200, "elasticsearch"),
    (6333, "qdrant"),
    (19530, "milvus"),
];

/// How the connection to a container encrypts: what its image serves out
/// of the box, since there is no certificate a client could verify for
/// `localhost`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalTls {
    /// The engine's "TLS when the server offers it" mode when it has one
    /// (`prefer`, `PREFERRED`), else off: the image serves no TLS.
    Plain,
    /// TLS without checking the certificate: the image serves TLS with a
    /// self-signed one (SQL Server, Elasticsearch 8 with security on…).
    Unverified,
}

/// The engine and the published port of a container, if it runs one.
pub fn engine_of(c: &Container) -> Option<(&'static str, &Published)> {
    let image = Image::parse(&c.image);
    let published = |port: u16| {
        // IPv4 first: Docker lists `0.0.0.0` and `::` for the same port.
        c.ports
            .iter()
            .filter(|p| p.container_port == port)
            .min_by_key(|p| p.host_ip.contains(':'))
    };
    let named = RULES.iter().find_map(|r| {
        if !(r.images.iter().any(|n| image.is(n)) && (r.when)(&image)) {
            return None;
        }
        r.ports
            .iter()
            .find_map(|p| published(*p))
            .map(|p| (r.driver, p))
    });
    if named.is_some() {
        return named;
    }
    // An image that names an engine but doesn't publish its port isn't
    // guessed from other ports.
    if RULES.iter().any(|r| r.images.iter().any(|n| image.is(n))) {
        return None;
    }
    BY_PORT
        .iter()
        .find_map(|(port, driver)| published(*port).map(|p| (*driver, p)))
}

/// The containers that run a database, as connections to import. `remote`
/// is the daemon's host when it isn't this machine (a `tcp://` or `ssh://`
/// Docker context): the published ports are there.
pub fn candidates(containers: &[Container], remote: Option<&str>) -> Vec<Candidate> {
    containers
        .iter()
        .filter(|c| c.running && !c.name.is_empty())
        .filter_map(|c| {
            let (driver, port) = engine_of(c)?;
            Some(candidate(c, driver, port, remote))
        })
        .collect()
}

/// Wildcard bindings are reached through `localhost`; a binding to one
/// address through that address.
fn host_of(ip: &str, remote: Option<&str>) -> String {
    if let Some(r) = remote.filter(|r| !r.is_empty()) {
        return r.to_string();
    }
    match ip.trim_matches(['[', ']']) {
        "" | "0.0.0.0" | "::" => "localhost".into(),
        ip => ip.to_string(),
    }
}

fn candidate(c: &Container, driver: &str, port: &Published, remote: Option<&str>) -> Candidate {
    let mut cand = Candidate::new(c.name.clone(), c.name.clone(), c.image.clone());
    cand.folder = vec![FOLDER.into()];
    let host = host_of(&port.host_ip, remote);
    let image = Image::parse(&c.image);
    let env = Env(&c.env);
    let cfg = &mut cand.config;
    cfg.driver = driver.to_string();
    cfg.host = host.clone();
    cfg.port = port.host_port;
    match driver {
        // The host is the endpoint's URL, without a port of its own.
        "libsql" => {
            cfg.host = format!("http://{}:{}", url_host(&host), port.host_port);
            cfg.port = 0;
        }
        "cosmosdb" => {
            cfg.host = format!("https://{}:{}/", url_host(&host), port.host_port);
            cfg.port = 0;
        }
        "dynamodb" => {
            cfg.options.insert(
                "endpoint_url".into(),
                format!("http://{}:{}", url_host(&host), port.host_port),
            );
            let region = env.get("AWS_REGION").or(env.get("AWS_DEFAULT_REGION"));
            cfg.options
                .insert("region".into(), region.unwrap_or("us-east-1").into());
            cfg.host = String::new();
            cfg.port = 0;
        }
        _ => {}
    }
    login(cfg, driver, &image, &env, &c.args, port.container_port);
    cand.local_tls = Some(local_tls(driver, &image, &env));
    cand
}

/// An IPv6 address inside a URL goes in brackets.
fn url_host(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

/// The container's variables, empty values as missing.
struct Env<'a>(&'a HashMap<String, String>);

impl Env<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }
    /// The first of these that is set.
    fn any(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|k| self.get(k))
    }
    fn truthy(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "true" | "yes" | "1" | "on"
            )
        })
    }
    fn falsy(&self, key: &str) -> bool {
        self.get(key).is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "false" | "no" | "0" | "off"
            )
        })
    }
}

/// The value of a command-line flag (`--requirepass x`, `--requirepass=x`)
/// in the container's entrypoint, command or a variable that holds
/// arguments (`REDIS_ARGS`).
fn flag(args: &[String], extra: Option<&str>, name: &str) -> Option<String> {
    let words: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .chain(extra)
        .flat_map(str::split_whitespace)
        .collect();
    words
        .iter()
        .enumerate()
        .find_map(|(i, w)| {
            if let Some(v) = w.strip_prefix(name).and_then(|r| r.strip_prefix('=')) {
                return Some(v.to_string());
            }
            (*w == name)
                .then(|| words.get(i + 1))
                .flatten()
                .map(|v| v.trim_matches(['"', '\'']).to_string())
        })
        .filter(|v| !v.is_empty())
}

fn set(cfg: &mut ConnectionConfig, user: Option<&str>, password: Option<&str>, db: Option<&str>) {
    if let Some(u) = user.filter(|u| !u.is_empty()) {
        cfg.username = Some(u.to_string());
    }
    if let Some(p) = password.filter(|p| !p.is_empty()) {
        cfg.password = Some(p.to_string());
    }
    if let Some(d) = db.filter(|d| !d.is_empty()) {
        cfg.database = d.to_string();
    }
}

/// The user, password and database of the container, from the variables
/// (or flags) its image documents. What the image doesn't say is left for
/// the user to fill in when connecting.
fn login(
    cfg: &mut ConnectionConfig,
    driver: &str,
    image: &Image,
    env: &Env,
    args: &[String],
    container_port: u16,
) {
    match driver {
        "postgres" | "timescaledb" | "greenplum" => {
            // The official image; Bitnami's spell them POSTGRESQL_*.
            let user = env
                .any(&["POSTGRES_USER", "POSTGRESQL_USERNAME"])
                .unwrap_or(if driver == "greenplum" {
                    "gpadmin"
                } else {
                    "postgres"
                });
            let password = env.any(&["POSTGRES_PASSWORD", "POSTGRESQL_PASSWORD"]);
            let db = env
                .any(&["POSTGRES_DB", "POSTGRESQL_DATABASE"])
                .unwrap_or(user);
            set(cfg, Some(user), password, Some(db));
        }
        "cockroachdb" => set(
            cfg,
            Some(env.get("COCKROACH_USER").unwrap_or("root")),
            env.get("COCKROACH_PASSWORD"),
            Some(env.get("COCKROACH_DATABASE").unwrap_or("defaultdb")),
        ),
        "yugabytedb" => set(
            cfg,
            Some(env.get("YSQL_USER").unwrap_or("yugabyte")),
            env.get("YSQL_PASSWORD"),
            Some(env.get("YSQL_DB").unwrap_or("yugabyte")),
        ),
        "materialize" => set(cfg, Some("materialize"), None, Some("materialize")),
        "risingwave" => set(cfg, Some("root"), None, Some("dev")),
        "cratedb" => set(cfg, Some("crate"), None, Some("doc")),
        "opengauss" => set(
            cfg,
            Some("gaussdb"),
            env.get("GS_PASSWORD"),
            Some("postgres"),
        ),
        "mysql" | "mariadb" => {
            // MariaDB's image reads its own names first, then MySQL's.
            let k = |name: &str| -> Vec<String> {
                if driver == "mariadb" {
                    vec![format!("MARIADB_{name}"), format!("MYSQL_{name}")]
                } else {
                    vec![format!("MYSQL_{name}")]
                }
            };
            let get = |name: &str| {
                k(name)
                    .iter()
                    .find_map(|key| env.get(key))
                    .map(str::to_string)
            };
            let db = get("DATABASE");
            match (get("ROOT_PASSWORD"), get("USER"), get("PASSWORD")) {
                (Some(root), _, _) => set(cfg, Some("root"), Some(&root), db.as_deref()),
                (None, Some(user), Some(pw)) => set(cfg, Some(&user), Some(&pw), db.as_deref()),
                _ => set(cfg, Some("root"), None, db.as_deref()),
            }
        }
        "tidb" | "starrocks" | "doris" => set(cfg, Some("root"), None, None),
        "singlestore" => set(cfg, Some("root"), env.get("ROOT_PASSWORD"), None),
        "oceanbase" => set(cfg, Some("root@test"), env.get("OB_TENANT_PASSWORD"), None),
        "databend" => set(
            cfg,
            Some(env.get("QUERY_DEFAULT_USER").unwrap_or("root")),
            env.get("QUERY_DEFAULT_PASSWORD"),
            None,
        ),
        "sqlserver" | "babelfish" => set(
            cfg,
            Some("sa"),
            env.any(&["MSSQL_SA_PASSWORD", "SA_PASSWORD"]),
            None,
        ),
        "oracle" => oracle_login(cfg, image, env),
        "mongodb" => {
            // Official and Percona images, MongoDB's Atlas local image, Bitnami's.
            let root_user =
                env.any(&["MONGO_INITDB_ROOT_USERNAME", "MONGODB_INITDB_ROOT_USERNAME"]);
            let root_pw = env.any(&["MONGO_INITDB_ROOT_PASSWORD", "MONGODB_INITDB_ROOT_PASSWORD"]);
            let db = env.any(&["MONGO_INITDB_DATABASE", "MONGODB_DATABASE"]);
            if let (Some(u), Some(p)) = (root_user, root_pw) {
                set(cfg, Some(u), Some(p), db);
                cfg.options.insert("auth_source".into(), "admin".into());
            } else if let Some(p) = env.get("MONGODB_ROOT_PASSWORD") {
                set(
                    cfg,
                    Some(env.get("MONGODB_ROOT_USER").unwrap_or("root")),
                    Some(p),
                    db,
                );
                cfg.options.insert("auth_source".into(), "admin".into());
            } else if let (Some(u), Some(p)) =
                (env.get("MONGODB_USERNAME"), env.get("MONGODB_PASSWORD"))
            {
                set(cfg, Some(u), Some(p), db);
                if let Some(d) = db {
                    cfg.options.insert("auth_source".into(), d.into());
                }
            } else {
                set(cfg, None, None, db);
            }
        }
        "redis" | "valkey" | "dragonfly" => {
            let password = env
                .any(&[
                    "REDIS_PASSWORD",
                    "VALKEY_PASSWORD",
                    "DFLY_requirepass",
                    "DFLY_REQUIREPASS",
                ])
                .map(str::to_string)
                .or_else(|| {
                    flag(
                        args,
                        env.any(&["REDIS_ARGS", "VALKEY_EXTRA_FLAGS", "REDIS_EXTRA_FLAGS"]),
                        "--requirepass",
                    )
                });
            set(cfg, None, password.as_deref(), None);
        }
        "etcd" => {
            if let Some(p) = env.get("ETCD_ROOT_PASSWORD") {
                set(cfg, Some("root"), Some(p), None);
            }
        }
        "clickhouse" => set(
            cfg,
            Some(
                env.any(&["CLICKHOUSE_USER", "CLICKHOUSE_ADMIN_USER"])
                    .unwrap_or("default"),
            ),
            env.any(&["CLICKHOUSE_PASSWORD", "CLICKHOUSE_ADMIN_PASSWORD"]),
            env.get("CLICKHOUSE_DB"),
        ),
        "trino" => set(cfg, Some("trino"), None, None),
        "presto" => set(cfg, Some("presto"), None, None),
        "starburst" => set(cfg, Some("admin"), None, None),
        "hana" => {
            let db = match container_port {
                39013 => Some("SYSTEMDB"),
                39017 | 39041 => Some("HXE"),
                _ => None,
            };
            let pw = flag(args, None, "--master-password");
            set(cfg, Some("SYSTEM"), pw.as_deref(), db);
        }
        "db2" => {
            let user = env.get("DB2INSTANCE").unwrap_or("db2inst1");
            let pw = env.get(&format!("{}_PASSWORD", user.to_ascii_uppercase()));
            set(cfg, Some(user), pw, env.get("DBNAME"));
        }
        "monetdb" => {
            let db = env
                .get("MDB_CREATE_DBS")
                .and_then(|d| d.split(',').next())
                .map(str::trim)
                .unwrap_or("monetdb");
            set(cfg, Some("monetdb"), env.get("MDB_DB_ADMIN_PASS"), Some(db));
        }
        "exasol" => set(cfg, Some("sys"), None, None),
        "vertica" => set(
            cfg,
            Some(env.get("APP_DB_USER").unwrap_or("dbadmin")),
            env.get("APP_DB_PASSWORD"),
            Some(env.get("VERTICA_DB_NAME").unwrap_or("VMart")),
        ),
        "firebird" => firebird_login(cfg, image, env),
        "informix" => {
            set(cfg, Some("informix"), None, None);
            cfg.options
                .insert("informix_server".into(), "informix".into());
        }
        "iris" => set(cfg, Some("_SYSTEM"), None, Some("USER")),
        "cubrid" => set(
            cfg,
            Some("dba"),
            None,
            Some(env.get("CUBRID_DB").unwrap_or("demodb")),
        ),
        "mimer" => set(cfg, Some("SYSADM"), env.get("MIMER_SYSADM_PASSWORD"), None),
        "altibase" | "machbase" => set(cfg, Some("sys"), None, None),
        "heavydb" => set(cfg, Some("admin"), None, Some("heavyai")),
        "virtuoso" => set(cfg, Some("dba"), env.get("DBA_PASSWORD"), None),
        "cassandra" | "scylladb" => {
            // Bitnami's image turns authentication on; the official one has none.
            if let Some(p) = env.get("CASSANDRA_PASSWORD") {
                set(
                    cfg,
                    Some(env.get("CASSANDRA_USER").unwrap_or("cassandra")),
                    Some(p),
                    None,
                );
            }
        }
        "elasticsearch" => {
            if !es_plain(image, env) {
                set(
                    cfg,
                    Some("elastic"),
                    env.any(&["ELASTIC_PASSWORD", "ELASTICSEARCH_PASSWORD"]),
                    None,
                );
            }
        }
        "opensearch" | "opendistro" => {
            if !opensearch_plain(env) {
                set(
                    cfg,
                    Some("admin"),
                    env.get("OPENSEARCH_INITIAL_ADMIN_PASSWORD"),
                    None,
                );
            }
        }
        "neo4j" => {
            // `NEO4J_AUTH=neo4j/secret`, or `none`; Bitnami's NEO4J_PASSWORD.
            match env.get("NEO4J_AUTH") {
                Some(a) if a.eq_ignore_ascii_case("none") => {}
                Some(a) => {
                    let (u, p) = a.split_once('/').unwrap_or(("neo4j", a));
                    set(cfg, Some(u), Some(p), None);
                }
                None => set(cfg, Some("neo4j"), env.get("NEO4J_PASSWORD"), None),
            }
        }
        "memgraph" => set(
            cfg,
            env.get("MEMGRAPH_USER"),
            env.get("MEMGRAPH_PASSWORD"),
            None,
        ),
        "orientdb" => set(cfg, Some("root"), env.get("ORIENTDB_ROOT_PASSWORD"), None),
        "couchdb" => set(
            cfg,
            env.get("COUCHDB_USER"),
            env.get("COUCHDB_PASSWORD"),
            None,
        ),
        "influxdb" => {
            // The image's first-run setup (DOCKER_INFLUXDB_INIT_*).
            if let Some(org) = env.get("DOCKER_INFLUXDB_INIT_ORG") {
                cfg.options.insert("org".into(), org.into());
            }
            if let Some(token) = env.get("DOCKER_INFLUXDB_INIT_ADMIN_TOKEN") {
                cfg.options.insert("token".into(), token.into());
            }
            set(cfg, None, None, env.get("DOCKER_INFLUXDB_INIT_BUCKET"));
        }
        "influxdb1" => set(
            cfg,
            env.any(&["INFLUXDB_ADMIN_USER", "INFLUXDB_USER"]),
            env.any(&["INFLUXDB_ADMIN_PASSWORD", "INFLUXDB_USER_PASSWORD"]),
            env.get("INFLUXDB_DB"),
        ),
        "iotdb" | "tdengine" => set(cfg, Some("root"), None, None),
        "qdrant" => {
            if let Some(k) = env.get("QDRANT__SERVICE__API_KEY") {
                cfg.options.insert("api_key".into(), k.into());
            }
        }
        "weaviate" => {
            if env.truthy("AUTHENTICATION_APIKEY_ENABLED") {
                if let Some(k) = env
                    .get("AUTHENTICATION_APIKEY_ALLOWED_KEYS")
                    .and_then(|ks| ks.split(',').next())
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                {
                    cfg.options.insert("api_key".into(), k.into());
                }
            }
        }
        "chroma" => {
            // Token authentication only: a basic one's credentials are a file.
            let token = env
                .get("CHROMA_SERVER_AUTHN_PROVIDER")
                .is_some_and(|p| p.to_ascii_lowercase().contains("token"));
            if let Some(t) = env.get("CHROMA_SERVER_AUTHN_CREDENTIALS").filter(|_| token) {
                cfg.options.insert("api_key".into(), t.into());
            }
        }
        _ => {}
    }
}

/// Oracle's images: gvenzl's (`ORACLE_PASSWORD`, `APP_USER`) and Oracle's own
/// (`ORACLE_PWD`, `ORACLE_PDB`). The service is the pluggable database the
/// image creates.
fn oracle_login(cfg: &mut ConnectionConfig, image: &Image, env: &Env) {
    let service = env
        .any(&["ORACLE_DATABASE", "ORACLE_PDB"])
        .map(str::to_string)
        .unwrap_or_else(|| {
            let r = &image.repo;
            if r.contains("free") {
                "FREEPDB1".into()
            } else if r.contains("enterprise") {
                "ORCLPDB1".into()
            } else if r.contains("11g") || image.tag.starts_with("11") {
                "XE".into()
            } else {
                "XEPDB1".into()
            }
        });
    match (env.get("APP_USER"), env.get("APP_USER_PASSWORD")) {
        (Some(u), Some(p)) => set(cfg, Some(u), Some(p), None),
        _ => set(
            cfg,
            Some("system"),
            env.any(&["ORACLE_PASSWORD", "ORACLE_PWD"]),
            None,
        ),
    }
    cfg.options.insert("service".into(), service);
    cfg.options
        .insert("connect_by".into(), "service_name".into());
}

/// Firebird's images keep the database files in their own folder.
fn firebird_login(cfg: &mut ConnectionConfig, image: &Image, env: &Env) {
    let dir = if image.repo.contains("jacobalberty") {
        "/firebird/data"
    } else {
        "/var/lib/firebird/data"
    };
    let db = env.get("FIREBIRD_DATABASE").map(|d| {
        if d.starts_with('/') {
            d.to_string()
        } else {
            format!("{dir}/{d}")
        }
    });
    match env.any(&["FIREBIRD_ROOT_PASSWORD", "ISC_PASSWORD"]) {
        Some(p) => set(cfg, Some("SYSDBA"), Some(p), db.as_deref()),
        None => set(
            cfg,
            env.get("FIREBIRD_USER"),
            env.get("FIREBIRD_PASSWORD"),
            db.as_deref(),
        ),
    }
}

/// Elasticsearch over plain HTTP: before 8 security was off by default,
/// from 8 it's on unless turned off (`xpack.security.enabled=false`);
/// Bitnami's image has it off unless asked for.
fn es_plain(image: &Image, env: &Env) -> bool {
    if env.falsy("xpack.security.enabled") || env.falsy("XPACK_SECURITY_ENABLED") {
        return true;
    }
    if image.repo.contains("bitnami") {
        return !(env.truthy("ELASTICSEARCH_ENABLE_SECURITY")
            && env.truthy("ELASTICSEARCH_ENABLE_REST_TLS"));
    }
    let major = image
        .tag
        .split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok());
    matches!(major, Some(m) if m < 8)
}

/// OpenSearch's security plugin (TLS with demo certificates) is on unless
/// turned off.
fn opensearch_plain(env: &Env) -> bool {
    env.truthy("DISABLE_SECURITY_PLUGIN")
        || env.truthy("plugins.security.disabled")
        || env.truthy("opendistro_security.disabled")
}

/// What the image serves (see [`LocalTls`]).
fn local_tls(driver: &str, image: &Image, env: &Env) -> LocalTls {
    match driver {
        "sqlserver" | "babelfish" | "cosmosdb" => LocalTls::Unverified,
        "elasticsearch" if !es_plain(image, env) => LocalTls::Unverified,
        "opensearch" | "opendistro" if !opensearch_plain(env) => LocalTls::Unverified,
        _ => LocalTls::Plain,
    }
}

/// Set the connection's TLS options for a container (see [`LocalTls`]),
/// by the driver's own TLS fields: its mode, skip-verify and verification
/// options. The legacy `encrypt` / `trust_server_certificate` pair follows,
/// for older versions of DBine.
pub fn set_local_tls(cfg: &mut ConnectionConfig, fields: &[Field], want: LocalTls) {
    let mode = fields.iter().find_map(|f| match &f.tls {
        Some(TlsRole::Mode { levels }) => Some((f.key, levels)),
        _ => None,
    });
    if want == LocalTls::Unverified {
        let mut ok = true;
        if let Some((key, levels)) = mode {
            match levels.iter().find(|(_, l)| *l > TlsLevel::Optional) {
                Some((v, _)) => {
                    cfg.options.insert(key.into(), (*v).into());
                }
                None => ok = false,
            }
        }
        for f in fields {
            match &f.tls {
                Some(TlsRole::SkipVerify { inverted }) => {
                    cfg.options.insert(
                        f.key.into(),
                        if *inverted { "false" } else { "true" }.into(),
                    );
                }
                Some(TlsRole::Verify { levels }) => {
                    if let Some((v, _)) = levels.iter().find(|(_, l)| *l == TlsLevel::Unverified) {
                        cfg.options.insert(f.key.into(), (*v).into());
                    }
                }
                _ => {}
            }
        }
        let level = cfg.tls_level(fields);
        // Without a way to skip the check it would fail on the image's
        // self-signed certificate: plain instead.
        if ok && (mode.is_none() || level == Some(TlsLevel::Unverified)) {
            let (e, t) = TlsLevel::Unverified.legacy_pair();
            cfg.encrypt = e;
            cfg.trust_server_certificate = t;
            return;
        }
    }
    let Some((key, levels)) = mode else {
        cfg.encrypt = false;
        cfg.trust_server_certificate = false;
        return;
    };
    let pick = levels
        .iter()
        .rev()
        .find(|(_, l)| *l == TlsLevel::Optional)
        .or_else(|| levels.iter().find(|(_, l)| *l == TlsLevel::Off));
    if let Some((v, l)) = pick {
        cfg.options.insert(key.into(), (*v).into());
        let (e, t) = l.legacy_pair();
        cfg.encrypt = e;
        cfg.trust_server_certificate = t;
    }
}

/// The endpoint's host when the Docker context points to another machine
/// (`tcp://host:2376`, `ssh://user@host`); `None` for this one (a Unix
/// socket, a Windows named pipe, `localhost`).
pub fn remote_host(endpoint: &str) -> Option<String> {
    let e = endpoint.trim();
    let rest = e
        .strip_prefix("tcp://")
        .or_else(|| e.strip_prefix("ssh://"))
        .or_else(|| e.strip_prefix("http://"))
        .or_else(|| e.strip_prefix("https://"))?;
    let rest = rest.split('/').next().unwrap_or("");
    let rest = rest.rsplit_once('@').map(|(_, h)| h).unwrap_or(rest);
    let host = if let Some(v6) = rest.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        rest.split(':').next().unwrap_or("")
    };
    match host {
        "" | "localhost" | "127.0.0.1" | "::1" => None,
        h => Some(h.to_string()),
    }
}

/// The scan result for Docker: `label` says which daemon was read.
pub fn found(label: &str, candidates: Vec<Candidate>) -> Found {
    Found {
        path: PathBuf::from(label),
        candidates,
        warnings: Vec::new(),
    }
}

#[cfg(test)]
mod tests;
