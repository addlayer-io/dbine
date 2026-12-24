//! The "Add…" menu of the setup: per-engine pieces of text, some with a
//! small form. They're written here, with the driver's own quoting, so a
//! host or a schema typed in the form can't break the statement either; the
//! UI only shows the inputs (labels are UI keys,
//! `connection:onConnect.templates.<id>` and `…inputs.<key>`) and appends
//! what [`render`] returns. Values that are secret are never inputs: a
//! template takes a variable name and writes `${NAME}`.

use super::text;
use dbine_driver::params::ParamValue;
use dbine_driver::{Driver, DriverInfo, Language};
use serde::Serialize;
use std::collections::BTreeMap;

/// What an input of a template takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// Text, written as a string literal.
    Text,
    /// A name (schema, database, role…): letters, digits, `_`, `$`, `#`,
    /// dotted parts; written as it is.
    Name,
    /// Names separated by commas.
    Names,
    /// A variable's name: written as `${NAME}`.
    Variable,
    /// Whole digits.
    Number,
    /// A checkbox (`true` / `false`).
    Bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct InputInfo {
    pub key: &'static str,
    pub kind: InputKind,
    pub default: &'static str,
}

/// A template as the UI lists it.
#[derive(Debug, Clone, Serialize)]
pub struct TemplateInfo {
    pub id: &'static str,
    pub inputs: Vec<InputInfo>,
}

type Render = fn(&Ctx) -> Result<String, String>;

struct Template {
    id: &'static str,
    applies: fn(&DriverInfo) -> bool,
    inputs: &'static [(&'static str, InputKind, &'static str)],
    render: Render,
}

use InputKind::*;

fn duckdb(i: &DriverInfo) -> bool {
    matches!(i.id, "duckdb" | "duckdb_files")
}
fn sql_dialect(d: &'static str) -> impl Fn(&DriverInfo) -> bool {
    move |i| i.language == Language::Sql && i.dialect == d
}
fn postgres(i: &DriverInfo) -> bool {
    sql_dialect("postgres")(i)
}
fn mysql(i: &DriverInfo) -> bool {
    sql_dialect("mysql")(i)
}
/// T-SQL with `USE`: SQL Server's family and Sybase ASE (not SQL Anywhere).
fn tsql(i: &DriverInfo) -> bool {
    sql_dialect("mssql")(i) || i.id == "sybase"
}
fn mssql(i: &DriverInfo) -> bool {
    sql_dialect("mssql")(i)
}
fn oracle(i: &DriverInfo) -> bool {
    sql_dialect("oracle")(i)
}
fn sqlite(i: &DriverInfo) -> bool {
    i.id == "sqlite"
}
fn sqlite_like(i: &DriverInfo) -> bool {
    sql_dialect("sqlite")(i)
}
fn snowflake(i: &DriverInfo) -> bool {
    i.id == "snowflake"
}
fn clickhouse(i: &DriverInfo) -> bool {
    sql_dialect("clickhouse")(i)
}
fn trino(i: &DriverInfo) -> bool {
    sql_dialect("trino")(i) && i.id != "athena"
}
fn databricks(i: &DriverInfo) -> bool {
    sql_dialect("databricks")(i)
}
fn bigquery(i: &DriverInfo) -> bool {
    i.id == "bigquery"
}
fn hive(i: &DriverInfo) -> bool {
    sql_dialect("hive")(i) || sql_dialect("sparksql")(i)
}
fn db2(i: &DriverInfo) -> bool {
    sql_dialect("db2")(i)
}
fn hana(i: &DriverInfo) -> bool {
    i.id == "hana"
}
fn vertica(i: &DriverInfo) -> bool {
    i.id == "vertica"
}
fn exasol(i: &DriverInfo) -> bool {
    i.id == "exasol"
}
fn teradata(i: &DriverInfo) -> bool {
    i.id == "teradata"
}
fn informix(i: &DriverInfo) -> bool {
    sql_dialect("informix")(i)
}
fn drill(i: &DriverInfo) -> bool {
    i.id == "drill"
}
fn ksql(i: &DriverInfo) -> bool {
    i.id == "ksqldb"
}
fn redis(i: &DriverInfo) -> bool {
    matches!(i.id, "redis" | "valkey" | "dragonfly")
}
fn mongo(i: &DriverInfo) -> bool {
    matches!(i.id, "mongodb" | "ferretdb" | "documentdb")
}
fn cql(i: &DriverInfo) -> bool {
    i.language == Language::Cql
}
fn bolt(i: &DriverInfo) -> bool {
    matches!(i.id, "neo4j" | "memgraph")
}
fn cypher(i: &DriverInfo) -> bool {
    matches!(i.id, "neo4j" | "memgraph" | "neptune")
}

const TEMPLATES: &[Template] = &[
    // ---- DuckDB ----
    Template {
        id: "duckdb_quack",
        applies: duckdb,
        inputs: &[
            ("server", Text, "localhost:9494"),
            ("alias", Name, "remote"),
            ("token", Variable, "QUACK_TOKEN"),
            ("use", Bool, "true"),
        ],
        render: |c| {
            let server = c.raw("server")?;
            let uri = if server.starts_with("quack:") {
                server.to_string()
            } else {
                format!("quack:{server}")
            };
            let alias = c.name("alias")?;
            let mut s = format!(
                "INSTALL quack;\nLOAD quack;\nATTACH IF NOT EXISTS {} AS {alias} (TOKEN {}{});\n",
                c.literal(&uri)?,
                c.var("token")?,
                c.read_only_option(", READ_ONLY")
            );
            if c.flag("use") {
                s.push_str(&format!("USE {alias};\n"));
            }
            Ok(s)
        },
    },
    Template {
        id: "duckdb_postgres",
        applies: duckdb,
        inputs: &[
            ("alias", Name, "pg"),
            ("host", Text, "localhost"),
            ("port", Number, "5432"),
            ("database", Text, "postgres"),
            ("user", Text, "postgres"),
            ("password", Variable, "PG_PASSWORD"),
        ],
        render: |c| attach_server(c, "postgres"),
    },
    Template {
        id: "duckdb_mysql",
        applies: duckdb,
        inputs: &[
            ("alias", Name, "my"),
            ("host", Text, "localhost"),
            ("port", Number, "3306"),
            ("database", Text, "mysql"),
            ("user", Text, "root"),
            ("password", Variable, "MYSQL_PASSWORD"),
        ],
        render: |c| attach_server(c, "mysql"),
    },
    Template {
        id: "duckdb_sqlite",
        applies: duckdb,
        inputs: &[("alias", Name, "lite"), ("file", Text, "")],
        render: |c| {
            Ok(format!(
                "INSTALL sqlite;\nLOAD sqlite;\nATTACH IF NOT EXISTS {} AS {} (TYPE sqlite{});\n",
                c.text("file")?,
                c.name("alias")?,
                c.read_only_option(", READ_ONLY")
            ))
        },
    },
    Template {
        id: "duckdb_extension",
        applies: duckdb,
        inputs: &[("extension", Name, "httpfs")],
        render: |c| {
            let e = c.name("extension")?;
            Ok(format!("INSTALL {e};\nLOAD {e};\n"))
        },
    },
    Template {
        id: "duckdb_s3",
        applies: duckdb,
        inputs: &[
            ("key_id", Variable, "AWS_ACCESS_KEY_ID"),
            ("secret", Variable, "AWS_SECRET_ACCESS_KEY"),
            ("region", Text, "us-east-1"),
        ],
        render: |c| {
            Ok(format!(
                "CREATE OR REPLACE SECRET s3 (TYPE s3, KEY_ID {}, SECRET {}, REGION {});\n",
                c.var("key_id")?,
                c.var("secret")?,
                c.text("region")?
            ))
        },
    },
    // ---- PostgreSQL and its family ----
    Template {
        id: "pg_search_path",
        applies: postgres,
        inputs: &[("schemas", Names, "public")],
        render: |c| Ok(format!("SET search_path TO {};\n", c.names("schemas")?)),
    },
    Template {
        id: "pg_statement_timeout",
        applies: postgres,
        inputs: &[("ms", Number, "30000")],
        render: |c| Ok(format!("SET statement_timeout = {};\n", c.number("ms")?)),
    },
    Template {
        id: "pg_role",
        applies: postgres,
        inputs: &[("role", Name, "")],
        render: |c| Ok(format!("SET ROLE {};\n", c.name("role")?)),
    },
    Template {
        id: "pg_time_zone",
        applies: postgres,
        inputs: &[("zone", Text, "UTC")],
        render: |c| Ok(format!("SET TIME ZONE {};\n", c.text("zone")?)),
    },
    // ---- MySQL and its family ----
    Template {
        id: "mysql_sql_mode",
        applies: mysql,
        inputs: &[("mode", Text, "STRICT_TRANS_TABLES,ANSI_QUOTES")],
        render: |c| Ok(format!("SET SESSION sql_mode = {};\n", c.text("mode")?)),
    },
    Template {
        id: "mysql_time_zone",
        applies: mysql,
        inputs: &[("zone", Text, "+00:00")],
        render: |c| Ok(format!("SET time_zone = {};\n", c.text("zone")?)),
    },
    Template {
        id: "use_database",
        applies: |i| mysql(i) || tsql(i) || clickhouse(i) || hive(i),
        inputs: &[("database", Name, "")],
        render: |c| Ok(format!("USE {};\n", c.name("database")?)),
    },
    // ---- SQL Server ----
    Template {
        id: "mssql_lock_timeout",
        applies: mssql,
        inputs: &[("ms", Number, "5000")],
        render: |c| Ok(format!("SET LOCK_TIMEOUT {};\n", c.number("ms")?)),
    },
    Template {
        id: "mssql_dateformat",
        applies: mssql,
        inputs: &[("format", Name, "ymd")],
        render: |c| {
            let f = c.raw("format")?.to_ascii_lowercase();
            if !matches!(f.as_str(), "mdy" | "dmy" | "ymd" | "ydm" | "myd" | "dym") {
                return Err("el formato de fecha es mdy, dmy, ymd, ydm, myd o dym".into());
            }
            Ok(format!("SET DATEFORMAT {f};\n"))
        },
    },
    Template {
        id: "mssql_language",
        applies: mssql,
        inputs: &[("language", Name, "us_english")],
        render: |c| Ok(format!("SET LANGUAGE {};\n", c.name("language")?)),
    },
    // ---- Oracle ----
    Template {
        id: "oracle_schema",
        applies: oracle,
        inputs: &[("schema", Name, "")],
        render: |c| {
            Ok(format!(
                "ALTER SESSION SET CURRENT_SCHEMA = {}\n/\n",
                c.name("schema")?
            ))
        },
    },
    Template {
        id: "oracle_nls_date",
        applies: oracle,
        inputs: &[("format", Text, "YYYY-MM-DD HH24:MI:SS")],
        render: |c| {
            Ok(format!(
                "ALTER SESSION SET NLS_DATE_FORMAT = {}\n/\n",
                c.text("format")?
            ))
        },
    },
    Template {
        id: "oracle_time_zone",
        applies: oracle,
        inputs: &[("zone", Text, "UTC")],
        render: |c| {
            Ok(format!(
                "ALTER SESSION SET TIME_ZONE = {}\n/\n",
                c.text("zone")?
            ))
        },
    },
    // ---- SQLite ----
    Template {
        id: "sqlite_foreign_keys",
        applies: sqlite_like,
        inputs: &[],
        render: |_| Ok("PRAGMA foreign_keys = ON;\n".into()),
    },
    Template {
        id: "sqlite_attach",
        applies: sqlite,
        inputs: &[("alias", Name, "other"), ("file", Text, "")],
        render: |c| {
            Ok(format!(
                "ATTACH DATABASE {} AS {};\n",
                c.text("file")?,
                c.name("alias")?
            ))
        },
    },
    // ---- Snowflake ----
    Template {
        id: "snowflake_context",
        applies: snowflake,
        inputs: &[
            ("role", Name, ""),
            ("warehouse", Name, ""),
            ("database", Name, ""),
            ("schema", Name, ""),
        ],
        render: |c| {
            let mut s = String::new();
            for (k, w) in [
                ("role", "ROLE"),
                ("warehouse", "WAREHOUSE"),
                ("database", "DATABASE"),
                ("schema", "SCHEMA"),
            ] {
                if !c.raw_or_empty(k).is_empty() {
                    s.push_str(&format!("USE {w} {};\n", c.name(k)?));
                }
            }
            if s.is_empty() {
                return Err("completá al menos un campo".into());
            }
            Ok(s)
        },
    },
    Template {
        id: "snowflake_query_tag",
        applies: snowflake,
        inputs: &[("label", Text, "dbine")],
        render: |c| {
            Ok(format!(
                "ALTER SESSION SET QUERY_TAG = {};\n",
                c.text("label")?
            ))
        },
    },
    Template {
        id: "snowflake_time_zone",
        applies: snowflake,
        inputs: &[("zone", Text, "UTC")],
        render: |c| {
            Ok(format!(
                "ALTER SESSION SET TIMEZONE = {};\n",
                c.text("zone")?
            ))
        },
    },
    // ---- ClickHouse ----
    Template {
        id: "clickhouse_max_execution_time",
        applies: clickhouse,
        inputs: &[("seconds", Number, "60")],
        render: |c| {
            Ok(format!(
                "SET max_execution_time = {};\n",
                c.number("seconds")?
            ))
        },
    },
    // ---- Trino, Presto, Starburst ----
    Template {
        id: "trino_use",
        applies: trino,
        inputs: &[("path", Name, "")],
        render: |c| Ok(format!("USE {};\n", c.name("path")?)),
    },
    Template {
        id: "trino_session",
        applies: trino,
        inputs: &[("name", Name, "query_max_run_time"), ("value", Text, "30m")],
        render: |c| {
            Ok(format!(
                "SET SESSION {} = {};\n",
                c.name("name")?,
                c.text("value")?
            ))
        },
    },
    // ---- Databricks ----
    Template {
        id: "databricks_use",
        applies: databricks,
        inputs: &[("catalog", Name, ""), ("schema", Name, "")],
        render: |c| {
            let mut s = String::new();
            if !c.raw_or_empty("catalog").is_empty() {
                s.push_str(&format!("USE CATALOG {};\n", c.name("catalog")?));
            }
            if !c.raw_or_empty("schema").is_empty() {
                s.push_str(&format!("USE SCHEMA {};\n", c.name("schema")?));
            }
            if s.is_empty() {
                return Err("completá al menos un campo".into());
            }
            Ok(s)
        },
    },
    // ---- BigQuery ----
    Template {
        id: "bigquery_dataset",
        applies: bigquery,
        inputs: &[("dataset", Text, "")],
        render: |c| Ok(format!("SET @@dataset_id = {};\n", c.text("dataset")?)),
    },
    Template {
        id: "bigquery_query_label",
        applies: bigquery,
        inputs: &[("label", Text, "app:dbine")],
        render: |c| Ok(format!("SET @@query_label = {};\n", c.text("label")?)),
    },
    // ---- Hive, Spark ----
    Template {
        id: "hive_set",
        applies: hive,
        inputs: &[("name", Name, ""), ("value", Name, "")],
        render: |c| Ok(format!("SET {}={};\n", c.name("name")?, c.name("value")?)),
    },
    // ---- Db2, SAP HANA, Vertica, Exasol, Teradata, Informix ----
    Template {
        id: "set_schema",
        applies: |i| db2(i) || hana(i),
        inputs: &[("schema", Name, "")],
        render: |c| Ok(format!("SET SCHEMA {};\n", c.name("schema")?)),
    },
    Template {
        id: "vertica_search_path",
        applies: vertica,
        inputs: &[("schemas", Names, "public")],
        render: |c| Ok(format!("SET SEARCH_PATH TO {};\n", c.names("schemas")?)),
    },
    Template {
        id: "exasol_schema",
        applies: exasol,
        inputs: &[("schema", Name, "")],
        render: |c| Ok(format!("OPEN SCHEMA {};\n", c.name("schema")?)),
    },
    Template {
        id: "teradata_database",
        applies: teradata,
        inputs: &[("database", Name, "")],
        render: |c| Ok(format!("DATABASE {};\n", c.name("database")?)),
    },
    Template {
        id: "informix_lock_wait",
        applies: informix,
        inputs: &[("seconds", Number, "10")],
        render: |c| Ok(format!("SET LOCK MODE TO WAIT {};\n", c.number("seconds")?)),
    },
    // ---- Drill, ksqlDB ----
    Template {
        id: "drill_use",
        applies: drill,
        inputs: &[("path", Name, "dfs.tmp")],
        render: |c| Ok(format!("USE {};\n", c.name("path")?)),
    },
    Template {
        id: "ksql_offset",
        applies: ksql,
        inputs: &[("value", Name, "earliest")],
        render: |c| {
            let v = c.raw("value")?.to_ascii_lowercase();
            if !matches!(v.as_str(), "earliest" | "latest") {
                return Err("el valor es earliest o latest".into());
            }
            Ok(format!("SET 'auto.offset.reset' = '{v}';\n"))
        },
    },
    // ---- Redis, Valkey, Dragonfly ----
    Template {
        id: "redis_select",
        applies: redis,
        inputs: &[("number", Number, "0")],
        render: |c| Ok(format!("SELECT {}\n", c.number("number")?)),
    },
    Template {
        id: "redis_client_name",
        applies: redis,
        inputs: &[("name", Name, "dbine")],
        render: |c| Ok(format!("CLIENT SETNAME {}\n", c.name("name")?)),
    },
    // ---- MongoDB ----
    Template {
        id: "mongo_use",
        applies: mongo,
        inputs: &[("database", Name, "")],
        render: |c| Ok(format!("use {}\n", c.name("database")?)),
    },
    // ---- Cassandra, ScyllaDB, Keyspaces ----
    Template {
        id: "cql_use",
        applies: cql,
        inputs: &[("keyspace", Name, "")],
        render: |c| Ok(format!("USE {};\n", c.name("keyspace")?)),
    },
    // ---- Neo4j, Memgraph, Neptune ----
    Template {
        id: "cypher_use",
        applies: bolt,
        inputs: &[("database", Name, "neo4j")],
        render: |c| Ok(format!(":use {}\n", c.name("database")?)),
    },
    Template {
        id: "cypher_param",
        applies: cypher,
        inputs: &[("name", Name, ""), ("value", Variable, "")],
        render: |c| {
            Ok(format!(
                ":param {} => {}\n",
                c.name("name")?,
                c.var("value")?
            ))
        },
    },
];

/// DuckDB's ATTACH of a PostgreSQL or MySQL server: a temporary secret
/// with the password's variable, then the ATTACH through it.
fn attach_server(c: &Ctx, kind: &str) -> Result<String, String> {
    let alias = c.name("alias")?;
    Ok(format!(
        "INSTALL {kind};\nLOAD {kind};\nCREATE OR REPLACE SECRET {alias}_secret (TYPE {kind}, HOST {}, PORT {}, DATABASE {}, USER {}, PASSWORD {});\nATTACH IF NOT EXISTS '' AS {alias} (TYPE {kind}, SECRET {alias}_secret{});\n",
        c.text("host")?,
        c.number("port")?,
        c.text("database")?,
        c.text("user")?,
        c.var("password")?,
        c.read_only_option(", READ_ONLY")
    ))
}

/// The templates of an engine (empty for those without sessions).
pub fn for_driver(info: &DriverInfo) -> Vec<TemplateInfo> {
    if !super::supported(info.id) {
        return Vec::new();
    }
    TEMPLATES
        .iter()
        .filter(|t| (t.applies)(info))
        .map(|t| TemplateInfo {
            id: t.id,
            inputs: t
                .inputs
                .iter()
                .map(|(key, kind, default)| InputInfo {
                    key,
                    kind: *kind,
                    default,
                })
                .collect(),
        })
        .collect()
}

/// Template `id`'s text for `driver` with the form's `inputs`.
/// `read_only`: the connection is read-only (an ATTACH gets `READ_ONLY`).
pub fn render(
    driver: &dyn Driver,
    id: &str,
    inputs: &BTreeMap<String, String>,
    read_only: bool,
) -> Result<String, String> {
    let info = driver.info();
    let t = TEMPLATES
        .iter()
        .find(|t| t.id == id && (t.applies)(info) && super::supported(info.id))
        .ok_or_else(|| format!("no hay una plantilla «{id}» para {}", info.name))?;
    let ctx = Ctx {
        driver,
        inputs,
        read_only,
        defaults: t.inputs,
    };
    (t.render)(&ctx)
}

struct Ctx<'a> {
    driver: &'a dyn Driver,
    inputs: &'a BTreeMap<String, String>,
    read_only: bool,
    defaults: &'static [(&'static str, InputKind, &'static str)],
}

/// A name as templates write it unquoted.
fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            let mut c = part.chars();
            matches!(c.next(), Some(f) if f.is_alphabetic() || f == '_')
                && c.all(|x| x.is_alphanumeric() || matches!(x, '_' | '$' | '#'))
        })
}

impl Ctx<'_> {
    fn raw_or_empty(&self, key: &str) -> String {
        match self.inputs.get(key) {
            Some(v) => v.trim().to_string(),
            None => self
                .defaults
                .iter()
                .find(|(k, ..)| *k == key)
                .map(|(_, _, d)| d.to_string())
                .unwrap_or_default(),
        }
    }
    /// The input as typed (trimmed); required.
    fn raw(&self, key: &str) -> Result<String, String> {
        let v = self.raw_or_empty(key);
        if v.is_empty() {
            return Err(format!("falta «{key}»"));
        }
        Ok(v)
    }
    fn literal(&self, v: &str) -> Result<String, String> {
        self.driver
            .param_literal(&ParamValue::Text(v.to_string()))
            .map_err(|e| e.to_string())
    }
    fn text(&self, key: &str) -> Result<String, String> {
        self.literal(&self.raw(key)?)
    }
    fn name(&self, key: &str) -> Result<String, String> {
        let v = self.raw(key)?;
        if !valid_name(&v) {
            return Err(format!(
                "«{v}» no es un nombre que se pueda escribir sin comillas: escribí la sentencia a mano"
            ));
        }
        Ok(v)
    }
    fn names(&self, key: &str) -> Result<String, String> {
        let v = self.raw(key)?;
        let parts: Vec<&str> = v
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.is_empty() || !parts.iter().all(|p| valid_name(p)) {
            return Err(format!(
                "«{v}» no son nombres que se puedan escribir sin comillas: escribí la sentencia a mano"
            ));
        }
        Ok(parts.join(", "))
    }
    fn number(&self, key: &str) -> Result<String, String> {
        let v = self.raw(key)?;
        if !v.chars().all(|c| c.is_ascii_digit()) || v.len() > 18 {
            return Err(format!("«{v}» no es un número entero"));
        }
        Ok(v)
    }
    fn var(&self, key: &str) -> Result<String, String> {
        let v = self.raw(key)?;
        if !text::valid_name(&v) {
            return Err(format!(
                "«{v}» no es un nombre de variable válido: letras, números y _, empezando con una letra"
            ));
        }
        Ok(format!("${{{v}}}"))
    }
    fn flag(&self, key: &str) -> bool {
        self.raw_or_empty(key) == "true"
    }
    fn read_only_option(&self, s: &'static str) -> &'static str {
        if self.read_only {
            s
        } else {
            ""
        }
    }
}

#[cfg(test)]
#[path = "templates_tests.rs"]
mod tests;
