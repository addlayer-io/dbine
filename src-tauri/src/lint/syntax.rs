//! The `syntax` rule: each engine's own grammar (sqlparser) reads the
//! statements DBine is sure it can trust it with, and what it can't read is
//! underlined. Engines whose SQL the parser doesn't follow get no check
//! (docs/engine-support.md, "Syntax check").

use sqlparser::dialect::{
    BigQueryDialect, ClickHouseDialect, DatabricksDialect, Dialect, DuckDbDialect, HiveDialect,
    MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect, RedshiftSqlDialect,
    SQLiteDialect, SnowflakeDialect, SparkSqlDialect, TeradataDialect,
};
use sqlparser::parser::ParserOptions;

/// The sqlparser grammar an engine's SQL is read with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Grammar {
    Postgres,
    Redshift,
    MySql,
    MsSql,
    Sqlite,
    Snowflake,
    BigQuery,
    ClickHouse,
    DuckDb,
    Hive,
    Databricks,
    Spark,
    Oracle,
    Teradata,
}

/// The engines (`DriverInfo::id`) checked while typing, with their grammar.
/// Any other engine gets no local check: Denodo, CrateDB and H2 speak
/// PostgreSQL's protocol with their own SQL; Databend, GreptimeDB and
/// Manticore MySQL's; Sybase ASE and SQL Anywhere are T-SQL variants the
/// parser doesn't follow; Timeplus is streaming SQL; the rest have no
/// grammar in the parser.
pub const ENGINES: &[(&str, Grammar)] = &[
    ("postgres", Grammar::Postgres),
    ("cockroachdb", Grammar::Postgres),
    ("greenplum", Grammar::Postgres),
    ("yugabytedb", Grammar::Postgres),
    ("timescaledb", Grammar::Postgres),
    ("kingbase", Grammar::Postgres),
    ("alloydb", Grammar::Postgres),
    ("cloudsql_postgres", Grammar::Postgres),
    ("aurora_postgres", Grammar::Postgres),
    ("edb", Grammar::Postgres),
    ("fujitsu", Grammar::Postgres),
    ("opengauss", Grammar::Postgres),
    ("cloudberry", Grammar::Postgres),
    ("greengage", Grammar::Postgres),
    ("yellowbrick", Grammar::Postgres),
    ("risingwave", Grammar::Postgres),
    ("materialize", Grammar::Postgres),
    ("dsql", Grammar::Postgres),
    ("redshift", Grammar::Redshift),
    ("mysql", Grammar::MySql),
    ("mariadb", Grammar::MySql),
    ("aurora-mysql", Grammar::MySql),
    ("cloudsql-mysql", Grammar::MySql),
    ("tidb", Grammar::MySql),
    ("oceanbase", Grammar::MySql),
    ("singlestore", Grammar::MySql),
    ("starrocks", Grammar::MySql),
    ("doris", Grammar::MySql),
    ("velodb", Grammar::MySql),
    ("sqlserver", Grammar::MsSql),
    ("azuresql", Grammar::MsSql),
    ("fabric", Grammar::MsSql),
    ("babelfish", Grammar::MsSql),
    ("sqlite", Grammar::Sqlite),
    ("libsql", Grammar::Sqlite),
    ("snowflake", Grammar::Snowflake),
    ("bigquery", Grammar::BigQuery),
    ("clickhouse", Grammar::ClickHouse),
    ("duckdb", Grammar::DuckDb),
    ("duckdb_files", Grammar::DuckDb),
    ("hive", Grammar::Hive),
    ("impala", Grammar::Hive),
    ("cloudera", Grammar::Hive),
    ("databricks", Grammar::Databricks),
    ("azure_databricks", Grammar::Databricks),
    ("spark", Grammar::Spark),
    ("kyuubi", Grammar::Spark),
    ("oracle", Grammar::Oracle),
    ("teradata", Grammar::Teradata),
];

impl Grammar {
    pub const ALL: [Grammar; 14] = [
        Grammar::Postgres,
        Grammar::Redshift,
        Grammar::MySql,
        Grammar::MsSql,
        Grammar::Sqlite,
        Grammar::Snowflake,
        Grammar::BigQuery,
        Grammar::ClickHouse,
        Grammar::DuckDb,
        Grammar::Hive,
        Grammar::Databricks,
        Grammar::Spark,
        Grammar::Oracle,
        Grammar::Teradata,
    ];

    /// The grammar of an engine (`DriverInfo::id`); `None`: no local syntax
    /// check.
    pub fn for_engine(id: &str) -> Option<Grammar> {
        ENGINES.iter().find(|(e, _)| *e == id).map(|(_, g)| *g)
    }

    pub fn slug(self) -> &'static str {
        match self {
            Grammar::Postgres => "postgres",
            Grammar::Redshift => "redshift",
            Grammar::MySql => "mysql",
            Grammar::MsSql => "mssql",
            Grammar::Sqlite => "sqlite",
            Grammar::Snowflake => "snowflake",
            Grammar::BigQuery => "bigquery",
            Grammar::ClickHouse => "clickhouse",
            Grammar::DuckDb => "duckdb",
            Grammar::Hive => "hive",
            Grammar::Databricks => "databricks",
            Grammar::Spark => "spark",
            Grammar::Oracle => "oracle",
            Grammar::Teradata => "teradata",
        }
    }

    pub(super) fn dialect(self) -> &'static dyn Dialect {
        match self {
            Grammar::Postgres => &PostgreSqlDialect {},
            Grammar::Redshift => &RedshiftSqlDialect {},
            Grammar::MySql => &MySqlDialect {},
            Grammar::MsSql => &MsSqlDialect {},
            Grammar::Sqlite => &SQLiteDialect {},
            Grammar::Snowflake => &SnowflakeDialect,
            Grammar::BigQuery => &BigQueryDialect,
            Grammar::ClickHouse => &ClickHouseDialect {},
            Grammar::DuckDb => &DuckDbDialect,
            Grammar::Hive => &HiveDialect {},
            Grammar::Databricks => &DatabricksDialect,
            Grammar::Spark => &SparkSqlDialect,
            Grammar::Oracle => &OracleDialect,
            Grammar::Teradata => &TeradataDialect,
        }
    }

    /// The parser's defaults; T-SQL runs statements one after the other
    /// without `;`.
    pub(super) fn options(self) -> ParserOptions {
        let o = ParserOptions::default();
        match self {
            Grammar::MsSql => ParserOptions {
                require_semicolon_stmt_delimiter: false,
                ..o
            },
            _ => o,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::parser::Parser;

    #[test]
    fn engines_map_to_their_grammar() {
        use Grammar::*;
        for (id, g) in [
            ("postgres", Postgres),
            ("dsql", Postgres),
            ("materialize", Postgres),
            ("redshift", Redshift),
            ("mysql", MySql),
            ("velodb", MySql),
            ("sqlserver", MsSql),
            ("babelfish", MsSql),
            ("sqlite", Sqlite),
            ("libsql", Sqlite),
            ("snowflake", Snowflake),
            ("bigquery", BigQuery),
            ("clickhouse", ClickHouse),
            ("duckdb", DuckDb),
            ("duckdb_files", DuckDb),
            ("hive", Hive),
            ("impala", Hive),
            ("databricks", Databricks),
            ("spark", Spark),
            ("kyuubi", Spark),
            ("oracle", Oracle),
            ("teradata", Teradata),
        ] {
            assert_eq!(Grammar::for_engine(id), Some(g), "{id}");
        }
        for id in [
            "denodo",
            "cratedb",
            "h2",
            "databend",
            "greptimedb",
            "manticore",
            "sybase",
            "sqlanywhere",
            "timeplus",
            "trino",
            "athena",
            "db2",
            "spanner",
            "hana",
            "firebird",
            "mongodb",
        ] {
            assert_eq!(Grammar::for_engine(id), None, "{id}");
        }
    }

    #[test]
    fn every_mapped_engine_is_a_sql_engine() {
        for (id, _) in ENGINES {
            let d = dbine_drivers::find(id).unwrap_or_else(|| panic!("{id}"));
            assert_eq!(d.info().language, dbine_driver::Language::Sql, "{id}");
        }
        for g in Grammar::ALL {
            assert!(ENGINES.iter().any(|(_, x)| *x == g), "{g:?} has no engine");
        }
    }

    #[test]
    fn tsql_reads_statements_without_semicolons() {
        let g = Grammar::MsSql;
        let n = Parser::new(g.dialect())
            .with_options(g.options())
            .try_with_sql("SELECT 1\nSELECT 2")
            .and_then(|mut p| p.parse_statements())
            .unwrap()
            .len();
        assert_eq!(n, 2);
    }
}
