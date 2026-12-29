//! Table designer, DDL, INSERT scripts and create templates per preset.
//!
//! Most engines go through the shared [`ddl`] builder with their own
//! [`SqlFlavor`]; the rest adjust its output (Sybase ASE identity, Informix
//! SERIAL and constraint names, Teradata MULTISET / PRIMARY INDEX) or write
//! their own (Hive and Impala).

use crate::presets::{LimitStyle, Preset};
use dbine_driver::aggregate::{RowLimit, SqlShape};
use dbine_driver::ddl::{self, AutoIncrement, SqlFlavor};
use dbine_driver::filter::{insert_where, sql_condition, ColumnFilter, FilterOp, SqlFilterStyle};
use dbine_driver::sort::{order_list, set_order_by, SortKey};
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::{
    kinds, Capabilities, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, Result,
    RowChange, TableSchema,
};
use serde_json::Value;

/// The engine behind a preset, for the parts that differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eng {
    Generic,
    Db2,
    Db2i,
    Db2zos,
    Ase,
    Sqla,
    Hive,
    Impala,
    /// Informix and GBase 8s.
    Informix,
    Teradata,
    Vertica,
    Exasol,
    Netezza,
    Altibase,
    Cubrid,
    Dameng,
    Ocient,
    /// Spark Thrift Server and Kyuubi (Hive DDL, Spark SQL).
    Spark,
    MonetDb,
    Virtuoso,
    Ingres,
    Mimer,
    /// InterSystems IRIS and Caché.
    Iris,
    OpenEdge,
    Zen,
    Sqream,
    MaxDb,
    Access,
    DBase,
    NuoDb,
    HeavyDb,
    Machbase,
    Ignite,
    Ignite3,
    NetSuite,
    /// Only behind the generic preset (the monitor goes by the DBMS name).
    SqlServer,
}

pub fn eng(p: &Preset) -> Eng {
    match p.id {
        "db2" => Eng::Db2,
        "db2i" => Eng::Db2i,
        "db2zos" => Eng::Db2zos,
        "sybase" => Eng::Ase,
        "sqlanywhere" => Eng::Sqla,
        "hive" => Eng::Hive,
        "impala" => Eng::Impala,
        "informix" | "gbase8s" => Eng::Informix,
        "teradata" => Eng::Teradata,
        "vertica" => Eng::Vertica,
        "exasol" => Eng::Exasol,
        "netezza" => Eng::Netezza,
        "altibase" => Eng::Altibase,
        "cubrid" => Eng::Cubrid,
        "dameng" => Eng::Dameng,
        "ocient" => Eng::Ocient,
        "spark" | "kyuubi" => Eng::Spark,
        "cloudera" => Eng::Hive,
        "monetdb" => Eng::MonetDb,
        "virtuoso" => Eng::Virtuoso,
        "ingres" => Eng::Ingres,
        "mimer" => Eng::Mimer,
        "iris" | "cache" => Eng::Iris,
        "openedge" => Eng::OpenEdge,
        "zen" => Eng::Zen,
        "sqream" => Eng::Sqream,
        "maxdb" => Eng::MaxDb,
        "access" => Eng::Access,
        "dbase" => Eng::DBase,
        "nuodb" => Eng::NuoDb,
        "heavydb" => Eng::HeavyDb,
        "machbase" => Eng::Machbase,
        "ignite" => Eng::Ignite,
        "ignite3" => Eng::Ignite3,
        "netsuite" => Eng::NetSuite,
        _ => Eng::Generic,
    }
}

/// Quoting outside a session (DDL and scripts): the preset's, or ANSI
/// double quotes for the generic preset.
pub fn quote(p: &Preset) -> Quote {
    p.quote.unwrap_or(Quote::Double)
}

pub fn flavor(p: &Preset) -> SqlFlavor {
    let base = SqlFlavor {
        quote: quote(p),
        ..SqlFlavor::ansi()
    };
    let ones = SqlFlavor {
        true_literal: "1",
        false_literal: "0",
        ..base
    };
    match eng(p) {
        // Unknown engine: nothing beyond SQL-92. Identity columns keep the
        // type name the driver reports (`int identity` on SQL Server).
        Eng::Generic | Eng::SqlServer | Eng::NetSuite => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            if_exists: false,
            ..ones
        },
        Eng::Db2 | Eng::Db2i => SqlFlavor {
            if_exists: false,
            ..base
        },
        Eng::Db2zos => SqlFlavor {
            if_exists: false,
            multi_row_insert: false,
            ..ones
        },
        Eng::Ase => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            if_exists: false,
            multi_row_insert: false,
            ..ones
        },
        Eng::Sqla => SqlFlavor {
            auto_increment: AutoIncrement::None,
            multi_row_insert: false,
            ..ones
        },
        Eng::Hive | Eng::Impala | Eng::Spark => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            ..base
        },
        Eng::Informix => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            multi_row_insert: false,
            true_literal: "'t'",
            false_literal: "'f'",
            ..base
        },
        Eng::Teradata => SqlFlavor {
            if_exists: false,
            multi_row_insert: false,
            ..ones
        },
        Eng::Vertica => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            multi_row_insert: false,
            ..base
        },
        Eng::Exasol => SqlFlavor {
            auto_increment: AutoIncrement::None,
            ..base
        },
        Eng::Netezza => SqlFlavor {
            auto_increment: AutoIncrement::None,
            multi_row_insert: false,
            ..base
        },
        Eng::Altibase => SqlFlavor {
            auto_increment: AutoIncrement::None,
            if_exists: false,
            multi_row_insert: false,
            ..ones
        },
        Eng::Cubrid => SqlFlavor {
            auto_increment: AutoIncrement::AutoIncrementKeyword,
            comment_on: false,
            inline_comments: true,
            ..ones
        },
        Eng::Dameng => SqlFlavor {
            auto_increment: AutoIncrement::Identity,
            if_exists: false,
            ..ones
        },
        Eng::Ocient => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            ..base
        },
        Eng::MonetDb => SqlFlavor {
            auto_increment: AutoIncrement::AutoIncrementKeyword,
            ..base
        },
        // Identity goes into the type (see `table_ddl`).
        Eng::Virtuoso | Eng::Iris | Eng::Zen | Eng::OpenEdge | Eng::Machbase => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            if_exists: false,
            multi_row_insert: false,
            ..ones
        },
        Eng::Ingres => SqlFlavor {
            if_exists: false,
            multi_row_insert: false,
            ..base
        },
        Eng::Mimer => SqlFlavor {
            auto_increment: AutoIncrement::None,
            if_exists: false,
            multi_row_insert: false,
            ..base
        },
        Eng::Sqream => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            ..base
        },
        Eng::MaxDb => SqlFlavor {
            auto_increment: AutoIncrement::None,
            if_exists: false,
            multi_row_insert: false,
            ..base
        },
        Eng::Access | Eng::DBase => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            if_exists: false,
            multi_row_insert: false,
            ..base
        },
        Eng::NuoDb => SqlFlavor {
            comment_on: false,
            ..base
        },
        Eng::HeavyDb => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            multi_row_insert: false,
            ..base
        },
        Eng::Ignite | Eng::Ignite3 => SqlFlavor {
            auto_increment: AutoIncrement::None,
            comment_on: false,
            ..base
        },
    }
}

/// The type name the catalog reports carries the identity marker
/// (`int identity`, `serial`): drop it when the flavor writes its own.
pub fn strips_identity_suffix(p: &Preset) -> bool {
    eng(p) != Eng::Generic
}

pub fn capabilities(p: &Preset) -> Capabilities {
    // Only where "database" is what the explorer lists and SQL creates it.
    let db = matches!(eng(p), Eng::Generic | Eng::Ase | Eng::Netezza);
    Capabilities {
        create_database: db,
        drop_database: db,
        foreign_keys: reports_foreign_keys(p),
        enforced_foreign_keys: enforces_foreign_keys(p),
        monitor: crate::monitor::supports(p),
        blocking: crate::blocking::supports_blocking(p),
        kill_session: crate::blocking::supports_kill(p),
        processes: crate::processes::supports(p),
        cancel_query: crate::processes::supports_cancel(p),
        database_properties: crate::properties::supported(p),
        jobs: crate::jobs::supported(p),
        scheduler: crate::scheduler::supported(p),
        // Db2 LUW 12.1.2+'s VECTOR (see `crate::vector`).
        vectors: eng(p) == Eng::Db2,
        statement_progress: false,
        statement_stats: false,
        top_statements: crate::top_statements::support(p),
        server_settings: crate::settings::supported(p),
        billed_metadata: false,
    }
}

/// A one-row query whose first column is NULL, without a table, that
/// [`crate::odbc::Conn::probe_len32`] reads to learn the width of the
/// driver's lengths; `None` (the probe is skipped: 64 bits) where there is
/// no such query for the engine. The generic preset goes by the DBMS name.
pub fn len_probe_sql(p: &Preset, dbms: &str) -> Option<&'static str> {
    let e = match eng(p) {
        Eng::Generic => crate::monitor::eng_from_dbms(dbms).unwrap_or(Eng::Generic),
        e => e,
    };
    match e {
        Eng::Db2 | Eng::Db2i | Eng::Db2zos => {
            Some("SELECT CAST(NULL AS INTEGER) FROM SYSIBM.SYSDUMMY1")
        }
        Eng::SqlServer | Eng::Ase | Eng::Sqla => Some("SELECT CAST(NULL AS INT)"),
        _ => None,
    }
}

/// The dialect whose string literal and case-insensitive contains the
/// cell editor's foreign-key list uses: the preset's own. On the generic
/// preset, the one of the DBMS its driver names (`SQL_DBMS_NAME`): ODBC
/// can't bind the search there, so it goes in as a literal, and a backend
/// whose strings read backslashes (MySQL, Snowflake, Spark…) needs them
/// escaped. `None` for a backend DBine doesn't recognize: its search isn't
/// sent (see [`lookup_text`]).
pub fn lookup_dialect(p: &Preset, dbms: &str) -> Option<&'static str> {
    if p.id != "odbc" {
        return Some(p.dialect);
    }
    let d = dbms.to_ascii_lowercase();
    let has = |s: &str| d.contains(s);
    // Engines with a DBine driver of their own, reached through a DSN.
    if has("mysql") || has("mariadb") {
        return Some("mysql");
    }
    for (name, dialect) in [
        ("snowflake", "snowflake"),
        ("databricks", "databricks"),
        ("postgres", "postgres"),
        ("oracle", "oracle"),
        ("sqlite", "sqlite"),
    ] {
        if has(name) {
            return Some(dialect);
        }
    }
    match crate::monitor::eng_from_dbms(dbms)? {
        Eng::SqlServer => Some("mssql"),
        e => crate::presets::PRESETS
            .iter()
            .find(|p| p.id != "odbc" && eng(p) == e)
            .map(|p| p.dialect),
    }
}

/// The foreign-key list's SQL shape on a connection: its own quoting and
/// row limit (those the browse uses, which a generic connection reads from
/// its driver), the dialect's case-insensitive contains (`ILIKE` on
/// Vertica, bracketed wildcards on Access, `LOWER … LIKE` elsewhere). The
/// T-SQL dialects quote with brackets here: `[` is a LIKE wildcard there,
/// and only then does the search escape it.
pub fn lookup_style(
    dialect: &str,
    quote: Quote,
    limit: LimitStyle,
) -> dbine_driver::lookup::LookupStyle {
    use dbine_driver::lookup::{Contains, LookupStyle};
    let contains = LookupStyle::for_dialect(dialect).map_or(Contains::LowerLike, |s| s.contains);
    let quote = if matches!(dialect, "sybase" | "mssql") {
        Quote::Bracket
    } else {
        quote
    };
    LookupStyle {
        quote,
        limit: match limit {
            LimitStyle::Limit => RowLimit::Limit,
            LimitStyle::Top => RowLimit::Top,
            LimitStyle::FetchFirst => RowLimit::FetchFirst,
            LimitStyle::First => RowLimit::First,
        },
        contains,
    }
}

/// The foreign-key list's statement as one text (ODBC doesn't bind it):
/// [`lookup_style`] of [`lookup_dialect`], the search as that dialect's
/// string literal. For a backend [`lookup_dialect`] doesn't know, a search
/// is refused (written the wrong way, it could end its string early), and
/// so is a name with a backslash: such a backend may read it as an escape
/// inside a quoted name (BigQuery, ClickHouse, Spanner), ending it early.
#[allow(clippy::too_many_arguments)]
pub fn lookup_text(
    p: &Preset,
    dbms: &str,
    quote: Quote,
    limit: LimitStyle,
    table: &dbine_driver::ObjectRef,
    key_columns: &[String],
    label_column: Option<&str>,
    search: &str,
    n: u32,
) -> Result<String> {
    use dbine_driver::lookup::{lookup_from, lookup_statement};
    let dialect = lookup_dialect(p, dbms);
    if dialect.is_none() {
        let names = [table.schema(), Some(table.name.as_str()), label_column]
            .into_iter()
            .flatten()
            .chain(key_columns.iter().map(String::as_str));
        for n in names {
            if n.contains('\\') {
                return Err(Error::Query(format!(
                    "DBine no sabe cómo cita los nombres «{dbms}» y no busca filas por un nombre con «\\»: «{n}»"
                )));
            }
        }
    }
    let style = lookup_style(dialect.unwrap_or(p.dialect), quote, limit);
    let from = lookup_from(&style, table.schema(), &table.name);
    let statement = lookup_statement(&style, &from, key_columns, label_column, search, n)?;
    statement.literal_text(&|v| match (v, dialect) {
        (dbine_driver::ParamValue::Text(t), Some(d)) => Ok(dbine_driver::params::sql_string(d, t)),
        (dbine_driver::ParamValue::Text(_), None) => Err(Error::Query(format!(
            "DBine no sabe cómo escribe los textos «{dbms}» y no le manda la búsqueda: elegí el tipo de conexión de ese motor para buscar"
        ))),
        _ => Err(Error::Unsupported(
            "este motor no recibe parámetros aparte del texto".into(),
        )),
    })
}

/// The keys the catalog reports are enforced, with their `ON DELETE` rule,
/// when rows are deleted (the data grid's delete preview). Not where they
/// are information only (Vertica, Netezza, NuoDB), where enforced and
/// unenforced ones look alike through ODBC (Teradata's soft references,
/// Virtuoso, Access), nor for a generic ODBC source, whose engine is unknown.
pub fn enforces_foreign_keys(p: &Preset) -> bool {
    reports_foreign_keys(p)
        && !matches!(
            eng(p),
            Eng::Generic
                | Eng::Vertica
                | Eng::Netezza
                | Eng::NuoDb
                | Eng::Teradata
                | Eng::Virtuoso
                | Eng::Access
        )
}

/// Foreign keys exist in the engine (enforced or informational) and the
/// ODBC catalog reports them.
pub fn reports_foreign_keys(p: &Preset) -> bool {
    !matches!(
        eng(p),
        Eng::Hive
            | Eng::Impala
            | Eng::Ocient
            | Eng::Spark
            | Eng::Sqream
            | Eng::HeavyDb
            | Eng::Machbase
            | Eng::Ignite
            | Eng::Ignite3
            | Eng::NetSuite
            | Eng::DBase
    )
}

/// The engine has user-defined indexes.
pub fn has_indexes(p: &Preset) -> bool {
    !matches!(
        eng(p),
        Eng::Hive
            | Eng::Impala
            | Eng::Vertica
            | Eng::Exasol
            | Eng::Netezza
            | Eng::Spark
            | Eng::Sqream
            | Eng::HeavyDb
            | Eng::NetSuite
    )
}

pub fn script_separator(p: &Preset) -> &'static str {
    match eng(p) {
        Eng::Ase | Eng::Sqla => "GO",
        _ => "",
    }
}

fn select(
    key: &'static str,
    label: &'static str,
    options: Vec<(&'static str, &'static str)>,
    help: &'static str,
) -> Field {
    Field::new(key, label, FieldKind::Select(options)).help(help)
}

fn text(
    key: &'static str,
    label: &'static str,
    placeholder: &'static str,
    help: &'static str,
) -> Field {
    Field::new(key, label, FieldKind::Text)
        .placeholder(placeholder)
        .help(help)
}

fn location() -> Field {
    text(
        "location",
        "Ubicación (LOCATION)",
        "hdfs:///ruta/tabla",
        "Directorio de los datos. Vacío: el del warehouse.",
    )
}

pub fn designer(p: &Preset) -> DesignerSpec {
    let e = eng(p);
    let types: Vec<&'static str> = match e {
        Eng::Generic | Eng::SqlServer | Eng::NetSuite => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "NUMERIC(18,2)",
            "REAL",
            "DOUBLE PRECISION",
            "FLOAT",
            "CHAR(10)",
            "VARCHAR(255)",
            "DATE",
            "TIME",
            "TIMESTAMP",
        ],
        Eng::Db2 | Eng::Db2i | Eng::Db2zos => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "DECFLOAT",
            "REAL",
            "DOUBLE",
            "CHAR(10)",
            "VARCHAR(255)",
            "CLOB",
            "GRAPHIC(10)",
            "VARGRAPHIC(255)",
            "BLOB",
            "VARBINARY(255)",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "BOOLEAN",
            "XML",
        ],
        Eng::Ase => vec![
            "int",
            "smallint",
            "tinyint",
            "bigint",
            "numeric(18,0)",
            "decimal(18,2)",
            "money",
            "float",
            "real",
            "char(10)",
            "varchar(255)",
            "univarchar(255)",
            "text",
            "unitext",
            "binary(16)",
            "varbinary(255)",
            "image",
            "bit",
            "date",
            "time",
            "datetime",
            "bigdatetime",
        ],
        Eng::Sqla => vec![
            "INTEGER",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "NUMERIC(18,2)",
            "DECIMAL(18,2)",
            "MONEY",
            "DOUBLE",
            "REAL",
            "CHAR(10)",
            "VARCHAR(255)",
            "NVARCHAR(255)",
            "LONG VARCHAR",
            "BINARY(16)",
            "VARBINARY(255)",
            "LONG BINARY",
            "BIT",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "UNIQUEIDENTIFIER",
            "XML",
        ],
        Eng::Hive | Eng::Spark => vec![
            "INT",
            "TINYINT",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "FLOAT",
            "DOUBLE",
            "STRING",
            "VARCHAR(255)",
            "CHAR(10)",
            "BOOLEAN",
            "BINARY",
            "DATE",
            "TIMESTAMP",
            "ARRAY<STRING>",
            "MAP<STRING,STRING>",
            "STRUCT<a:INT,b:STRING>",
        ],
        Eng::Impala => vec![
            "INT",
            "TINYINT",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "FLOAT",
            "DOUBLE",
            "STRING",
            "VARCHAR(255)",
            "CHAR(10)",
            "BOOLEAN",
            "BINARY",
            "DATE",
            "TIMESTAMP",
        ],
        Eng::Informix => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "INT8",
            "SERIAL",
            "BIGSERIAL",
            "DECIMAL(18,2)",
            "MONEY(16,2)",
            "FLOAT",
            "SMALLFLOAT",
            "CHAR(10)",
            "VARCHAR(255)",
            "LVARCHAR(2048)",
            "NCHAR(10)",
            "NVARCHAR(255)",
            "TEXT",
            "BYTE",
            "CLOB",
            "BLOB",
            "BOOLEAN",
            "DATE",
            "DATETIME YEAR TO SECOND",
            "DATETIME YEAR TO FRACTION(3)",
            "INTERVAL DAY TO SECOND",
        ],
        Eng::Teradata => vec![
            "INTEGER",
            "SMALLINT",
            "BYTEINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "NUMBER",
            "FLOAT",
            "CHAR(10)",
            "VARCHAR(255)",
            "VARCHAR(255) CHARACTER SET UNICODE",
            "CLOB",
            "BYTE(16)",
            "VARBYTE(255)",
            "BLOB",
            "DATE",
            "TIME",
            "TIMESTAMP(6)",
            "INTERVAL DAY TO SECOND",
            "JSON",
            "XML",
        ],
        Eng::Vertica => vec![
            "INTEGER",
            "BIGINT",
            "NUMERIC(18,2)",
            "FLOAT",
            "CHAR(10)",
            "VARCHAR(255)",
            "LONG VARCHAR",
            "BOOLEAN",
            "BINARY(16)",
            "VARBINARY(255)",
            "LONG VARBINARY",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "TIMESTAMPTZ",
            "INTERVAL",
            "UUID",
        ],
        Eng::Exasol => vec![
            "DECIMAL(18,0)",
            "DECIMAL(18,2)",
            "INTEGER",
            "BIGINT",
            "DOUBLE PRECISION",
            "CHAR(10)",
            "VARCHAR(2000000)",
            "VARCHAR(255)",
            "BOOLEAN",
            "DATE",
            "TIMESTAMP",
            "TIMESTAMP WITH LOCAL TIME ZONE",
            "INTERVAL DAY TO SECOND",
            "GEOMETRY",
            "HASHTYPE",
        ],
        Eng::Netezza => vec![
            "INTEGER",
            "SMALLINT",
            "BYTEINT",
            "BIGINT",
            "NUMERIC(18,2)",
            "REAL",
            "DOUBLE PRECISION",
            "CHAR(10)",
            "VARCHAR(255)",
            "NCHAR(10)",
            "NVARCHAR(255)",
            "BOOLEAN",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "INTERVAL",
            "VARBINARY(255)",
        ],
        Eng::Altibase => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "NUMERIC(18,2)",
            "NUMBER",
            "FLOAT",
            "DOUBLE",
            "REAL",
            "CHAR(10)",
            "VARCHAR(255)",
            "NCHAR(10)",
            "NVARCHAR(255)",
            "CLOB",
            "BLOB",
            "BYTE(16)",
            "VARBYTE(255)",
            "DATE",
        ],
        Eng::Cubrid => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "NUMERIC(18,2)",
            "FLOAT",
            "DOUBLE",
            "MONETARY",
            "CHAR(10)",
            "VARCHAR(255)",
            "STRING",
            "BIT VARYING(256)",
            "CLOB",
            "BLOB",
            "DATE",
            "TIME",
            "DATETIME",
            "TIMESTAMP",
            "ENUM('a','b')",
            "JSON",
        ],
        Eng::Dameng => vec![
            "INT",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "NUMBER(18,2)",
            "DECIMAL(18,2)",
            "FLOAT",
            "DOUBLE",
            "CHAR(10)",
            "VARCHAR(255)",
            "VARCHAR2(255)",
            "TEXT",
            "CLOB",
            "BLOB",
            "BIT",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "DATETIME",
        ],
        Eng::Ocient => vec![
            "INT",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "FLOAT",
            "DOUBLE",
            "CHAR(10)",
            "VARCHAR(255)",
            "BOOLEAN",
            "BINARY(16)",
            "VARBINARY(255)",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "UUID",
            "IP",
            "POINT",
        ],
        Eng::MonetDb => vec![
            "INT",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "HUGEINT",
            "DECIMAL(18,2)",
            "REAL",
            "DOUBLE",
            "BOOLEAN",
            "CHAR(10)",
            "VARCHAR(255)",
            "CLOB",
            "BLOB",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "TIMESTAMP WITH TIME ZONE",
            "INTERVAL SECOND",
            "UUID",
            "JSON",
            "INET",
            "URL",
        ],
        Eng::Virtuoso => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "REAL",
            "DOUBLE PRECISION",
            "CHAR(10)",
            "VARCHAR(255)",
            "NVARCHAR(255)",
            "LONG VARCHAR",
            "LONG NVARCHAR",
            "VARBINARY(255)",
            "LONG VARBINARY",
            "DATE",
            "TIME",
            "DATETIME",
            "TIMESTAMP",
            "ANY",
        ],
        Eng::Ingres => vec![
            "INTEGER",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "FLOAT",
            "MONEY",
            "CHAR(10)",
            "VARCHAR(255)",
            "NCHAR(10)",
            "NVARCHAR(255)",
            "LONG VARCHAR",
            "BYTE(16)",
            "VARBYTE(255)",
            "LONG BYTE",
            "BOOLEAN",
            "ANSIDATE",
            "TIME",
            "TIMESTAMP",
            "INTERVAL DAY TO SECOND",
        ],
        Eng::Mimer => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "REAL",
            "DOUBLE PRECISION",
            "FLOAT",
            "CHAR(10)",
            "VARCHAR(255)",
            "NCHAR(10)",
            "NVARCHAR(255)",
            "CLOB",
            "NCLOB",
            "BINARY(16)",
            "VARBINARY(255)",
            "BLOB",
            "BOOLEAN",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "INTERVAL DAY TO SECOND",
        ],
        Eng::Iris => vec![
            "INTEGER",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "NUMERIC(18,2)",
            "DOUBLE",
            "VARCHAR(255)",
            "LONGVARCHAR",
            "VARBINARY(255)",
            "LONGVARBINARY",
            "BIT",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "POSIXTIME",
        ],
        Eng::OpenEdge => vec![
            "INTEGER",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "NUMERIC(18,2)",
            "REAL",
            "FLOAT",
            "DOUBLE PRECISION",
            "CHARACTER(10)",
            "VARCHAR(255)",
            "LVARCHAR",
            "CLOB",
            "BLOB",
            "BIT",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "TIMESTAMP WITH TIME ZONE",
            "VARBINARY(255)",
        ],
        Eng::Zen => vec![
            "INTEGER",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "UBIGINT",
            "DECIMAL(18,2)",
            "NUMERIC(18,2)",
            "REAL",
            "DOUBLE",
            "MONEY",
            "CHAR(10)",
            "VARCHAR(255)",
            "NVARCHAR(255)",
            "LONGVARCHAR",
            "BINARY(16)",
            "LONGVARBINARY",
            "BIT",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "DATETIME",
            "UNIQUEIDENTIFIER",
            "AUTOTIMESTAMP",
        ],
        Eng::Sqream => vec![
            "BOOL",
            "TINYINT",
            "SMALLINT",
            "INT",
            "BIGINT",
            "NUMERIC(18,2)",
            "REAL",
            "DOUBLE",
            "TEXT",
            "TEXT(255)",
            "DATE",
            "DATETIME",
            "DATETIME2",
        ],
        Eng::MaxDb => vec![
            "INTEGER",
            "SMALLINT",
            "FIXED(18,2)",
            "FLOAT(38)",
            "CHAR(10)",
            "VARCHAR(255)",
            "CHAR(10) BYTE",
            "VARCHAR(255) UNICODE",
            "LONG",
            "LONG UNICODE",
            "LONG BYTE",
            "BOOLEAN",
            "DATE",
            "TIME",
            "TIMESTAMP",
        ],
        Eng::Access => vec![
            "LONG",
            "INTEGER",
            "SHORT",
            "BYTE",
            "DECIMAL(18,2)",
            "CURRENCY",
            "DOUBLE",
            "SINGLE",
            "TEXT(255)",
            "LONGTEXT",
            "YESNO",
            "DATETIME",
            "GUID",
            "LONGBINARY",
        ],
        Eng::DBase => vec![
            "CHAR(10)",
            "VARCHAR(254)",
            "NUMERIC(10,2)",
            "FLOAT",
            "DATE",
            "BIT",
            "MEMO",
        ],
        Eng::NuoDb => vec![
            "INTEGER",
            "SMALLINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "DOUBLE",
            "BOOLEAN",
            "CHAR(10)",
            "VARCHAR(255)",
            "STRING",
            "CLOB",
            "BLOB",
            "BINARY(16)",
            "VARBINARY(255)",
            "DATE",
            "TIME",
            "TIMESTAMP",
        ],
        Eng::HeavyDb => vec![
            "SMALLINT",
            "INTEGER",
            "BIGINT",
            "DECIMAL(18,2)",
            "FLOAT",
            "DOUBLE",
            "BOOLEAN",
            "TEXT ENCODING DICT(32)",
            "TEXT ENCODING NONE",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "POINT",
            "LINESTRING",
            "POLYGON",
            "MULTIPOLYGON",
        ],
        Eng::Machbase => vec![
            "SHORT",
            "INTEGER",
            "LONG",
            "FLOAT",
            "DOUBLE",
            "VARCHAR(255)",
            "TEXT",
            "BINARY",
            "DATETIME",
            "IPV4",
            "IPV6",
            "JSON",
        ],
        Eng::Ignite | Eng::Ignite3 => vec![
            "INT",
            "SMALLINT",
            "TINYINT",
            "BIGINT",
            "DECIMAL(18,2)",
            "REAL",
            "DOUBLE",
            "BOOLEAN",
            "CHAR(10)",
            "VARCHAR(255)",
            "VARBINARY(255)",
            "DATE",
            "TIME",
            "TIMESTAMP",
            "UUID",
        ],
    };
    let mut types = types;
    if e == Eng::Db2 {
        // Db2 LUW 12.1.2 and later (see `crate::vector`); no vector
        // indexes in that release.
        types.push("VECTOR(1536, FLOAT32)");
        types.push("VECTOR(1536, INT8)");
    }
    let mut d = DesignerSpec::sql_table(types);
    d.schemas = p.has_schemas;
    d.comments = flavor(p).comment_on || flavor(p).inline_comments;
    d.indexes = has_indexes(p);
    d.foreign_keys = reports_foreign_keys(p);
    match e {
        // The generic builder can't know the engine's identity syntax.
        Eng::Generic
        | Eng::SqlServer
        | Eng::NetSuite
        | Eng::Altibase
        | Eng::OpenEdge
        | Eng::Mimer => d.auto_increment = false,
        Eng::Sqream | Eng::HeavyDb | Eng::Machbase => {
            d.primary_key = false;
            d.auto_increment = false;
        }
        Eng::DBase => {
            d.primary_key = false;
            d.auto_increment = false;
            d.defaults = false;
        }
        Eng::Ignite => {
            d.auto_increment = false;
            d.table_options = vec![text(
                "with",
                "Opciones (WITH)",
                "template=partitioned,backups=1",
                "Parámetros de la caché de la tabla, sin comillas: template, backups, affinity_key, cache_name…",
            )];
        }
        Eng::Ignite3 => d.auto_increment = false,
        Eng::Hive | Eng::Spark => {
            d.primary_key = false;
            d.auto_increment = false;
            d.defaults = false;
            d.nullability = false;
            d.comments = true;
            d.table_options = vec![
                select(
                    "stored_as",
                    "Formato (STORED AS)",
                    vec![
                        ("", "(el predeterminado)"),
                        ("ORC", "ORC"),
                        ("PARQUET", "Parquet"),
                        ("TEXTFILE", "Texto"),
                        ("AVRO", "Avro"),
                        ("SEQUENCEFILE", "SequenceFile"),
                        ("RCFILE", "RCFile"),
                        ("JSONFILE", "JSON"),
                    ],
                    "",
                ),
                text(
                    "partitioned_by",
                    "Particionada por (PARTITIONED BY)",
                    "anio INT, mes INT",
                    "Columnas de partición con su tipo. No van en la lista de columnas.",
                ),
                location(),
            ];
        }
        Eng::Impala => {
            d.auto_increment = false;
            d.comments = true;
            d.table_options = vec![
                select(
                    "stored_as",
                    "Formato (STORED AS)",
                    vec![
                        ("", "(el predeterminado)"),
                        ("PARQUET", "Parquet"),
                        ("KUDU", "Kudu"),
                        ("ICEBERG", "Iceberg"),
                        ("TEXTFILE", "Texto"),
                        ("AVRO", "Avro"),
                        ("SEQUENCEFILE", "SequenceFile"),
                        ("RCFILE", "RCFile"),
                    ],
                    "Clave primaria, NOT NULL y valores por defecto solo se aplican a las tablas Kudu.",
                ),
                text(
                    "partitioned_by",
                    "Partición",
                    "anio INT, mes INT",
                    "Tablas HDFS: columnas de PARTITIONED BY con su tipo (no van en la lista de columnas). Kudu: lo que sigue a PARTITION BY, por ejemplo HASH (id) PARTITIONS 4.",
                ),
                location(),
            ];
        }
        Eng::Teradata => {
            d.table_options = vec![
                select(
                    "table_kind",
                    "Tipo de tabla",
                    vec![("MULTISET", "MULTISET (admite filas duplicadas)"), ("SET", "SET (sin filas duplicadas)")],
                    "",
                ),
                text(
                    "primary_index",
                    "Índice primario (PRIMARY INDEX)",
                    "id",
                    "Columnas separadas por coma. Vacío: el que elija Teradata (la clave primaria, si hay). NO para NO PRIMARY INDEX.",
                ),
            ];
        }
        Eng::Netezza => {
            d.auto_increment = false;
            d.table_options = vec![text(
                "distribute_on",
                "Distribución (DISTRIBUTE ON)",
                "id",
                "Columnas separadas por coma, o RANDOM. Vacío: la predeterminada.",
            )];
        }
        Eng::Ocient => {
            d.primary_key = false;
        }
        _ => {}
    }
    d
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Removes the explicit ` NULL` of nullable columns (engines where it isn't
/// valid syntax or is the default anyway).
fn strip_explicit_null(ddl: &str) -> String {
    ddl.lines()
        .map(|l| {
            if !l.starts_with("    ") {
                return l.to_string();
            }
            let (body, comma) = match l.strip_suffix(',') {
                Some(b) => (b, ","),
                None => (l, ""),
            };
            match body.strip_suffix(" NULL") {
                Some(b) if !b.ends_with(" NOT") => format!("{b}{comma}"),
                _ => l.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn cols(q: Quote, c: &[String]) -> String {
    c.iter()
        .map(|c| quote_ident(q, c))
        .collect::<Vec<_>>()
        .join(", ")
}

fn opt<'a>(t: &'a TableSchema, key: &str) -> Option<&'a str> {
    t.options
        .get(key)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

/// Identity written into the type (or as a default) where the flavor has
/// no keyword for it.
pub fn identity_in_type(e: Eng, c: &mut dbine_driver::ColumnDef) {
    if !c.auto_increment {
        return;
    }
    match e {
        Eng::Ase | Eng::Exasol | Eng::Virtuoso => c.data_type = format!("{} IDENTITY", c.data_type),
        Eng::Sqla => c.default_value = Some("AUTOINCREMENT".into()),
        Eng::MaxDb => c.default_value = Some("SERIAL".into()),
        Eng::Iris => c.data_type = "IDENTITY".into(),
        Eng::Access => c.data_type = "COUNTER".into(),
        Eng::Zen => {
            let big = c.data_type.to_ascii_lowercase().contains("big");
            c.data_type = if big {
                "BIGIDENTITY".into()
            } else {
                "IDENTITY".into()
            };
        }
        Eng::Informix => {
            let big = ["bigint", "int8", "bigserial", "serial8"]
                .iter()
                .any(|b| c.data_type.to_ascii_lowercase().contains(b));
            c.data_type = if big {
                "BIGSERIAL".into()
            } else {
                "SERIAL".into()
            };
        }
        Eng::Vertica => c.data_type = "IDENTITY".into(),
        _ => {}
    }
}

pub fn table_ddl(p: &Preset, t: &TableSchema, parts: DdlParts) -> String {
    let e = eng(p);
    if matches!(e, Eng::Hive | Eng::Impala | Eng::Spark) {
        return hive_ddl(if e == Eng::Impala { e } else { Eng::Hive }, t, parts);
    }
    let f = flavor(p);
    let mut t = t.clone();
    for c in t.columns.iter_mut() {
        identity_in_type(e, c);
    }
    if !has_indexes(p) {
        t.indexes.clear();
    }
    if !reports_foreign_keys(p) {
        t.foreign_keys.clear();
    }
    let pk_name = t
        .primary_key
        .as_ref()
        .and_then(|k| k.name.clone())
        .filter(|n| !n.is_empty());
    if e == Eng::Informix {
        // Informix names constraints after them: `PRIMARY KEY (…) CONSTRAINT n`.
        if let Some(k) = t.primary_key.as_mut() {
            k.name = None;
        }
    }
    let custom_indexes = e == Eng::Teradata;
    let custom_fks = e == Eng::Informix;
    let base = DdlParts {
        indexes: parts.indexes && !custom_indexes,
        foreign_keys: parts.foreign_keys && !custom_fks,
        ..parts
    };
    let mut s = ddl::table_ddl(&f, &t, base);
    let q = f.quote;
    let name = qualified_name(q, t.schema.as_deref().filter(|s| !s.is_empty()), &t.name);

    match e {
        Eng::Ase => s = s.replace(" IDENTITY NOT NULL", " IDENTITY"),
        Eng::Informix if parts.create => {
            if let (Some(n), Some(k)) = (&pk_name, &t.primary_key) {
                let clause = format!("    PRIMARY KEY ({})", cols(q, &k.columns));
                s = s.replace(
                    &clause,
                    &format!("{clause} CONSTRAINT {}", quote_ident(q, n)),
                );
            }
            // CHECK (…) CONSTRAINT n: the name goes after.
            if !t.checks.is_empty() {
                s = crate::structure::informix_checks(&s);
            }
        }
        Eng::Teradata if parts.create => {
            let kind = match opt(&t, "table_kind") {
                Some(k) if k.eq_ignore_ascii_case("SET") => "SET",
                _ => "MULTISET",
            };
            s = s.replacen("CREATE TABLE ", &format!("CREATE {kind} TABLE "), 1);
            if let Some(pi) = opt(&t, "primary_index") {
                let clause = if pi.eq_ignore_ascii_case("NO") {
                    " NO PRIMARY INDEX".to_string()
                } else {
                    let c: Vec<String> = pi
                        .split(',')
                        .map(|c| c.trim())
                        .filter(|c| !c.is_empty())
                        .map(String::from)
                        .collect();
                    format!(" PRIMARY INDEX ({})", cols(q, &c))
                };
                s = s.replacen("\n);", &format!("\n){clause};"), 1);
            }
        }
        Eng::Ignite if parts.create => {
            if let Some(w) = opt(&t, "with") {
                let w = w.trim().trim_matches('"').replace('"', "");
                s = s.replacen("\n);", &format!("\n) WITH \"{w}\";"), 1);
            }
        }
        Eng::Netezza if parts.create => {
            if let Some(d) = opt(&t, "distribute_on") {
                let clause = if d.eq_ignore_ascii_case("RANDOM") {
                    " DISTRIBUTE ON RANDOM".to_string()
                } else {
                    let c: Vec<String> = d
                        .split(',')
                        .map(|c| c.trim())
                        .filter(|c| !c.is_empty())
                        .map(String::from)
                        .collect();
                    format!(" DISTRIBUTE ON ({})", cols(q, &c))
                };
                s = s.replacen("\n);", &format!("\n){clause};"), 1);
            }
        }
        _ => {}
    }
    if !matches!(e, Eng::Generic | Eng::SqlServer | Eng::Ase | Eng::Sqla) {
        s = strip_explicit_null(&s);
    }

    let mut extra: Vec<String> = Vec::new();
    if parts.indexes && custom_indexes {
        // Teradata: CREATE [UNIQUE] INDEX name (cols) ON table.
        for ix in &t.indexes {
            extra.push(format!(
                "CREATE {}INDEX {} ({}) ON {name};",
                if ix.unique { "UNIQUE " } else { "" },
                quote_ident(q, &ix.name),
                cols(q, &ix.columns)
            ));
        }
    }
    if parts.foreign_keys && custom_fks {
        // Informix: ADD CONSTRAINT FOREIGN KEY … [CONSTRAINT name]; only
        // ON DELETE CASCADE exists.
        for fk in &t.foreign_keys {
            let target = qualified_name(
                q,
                fk.ref_schema
                    .as_deref()
                    .or(t.schema.as_deref())
                    .filter(|s| !s.is_empty()),
                &fk.ref_table,
            );
            let mut st = format!(
                "ALTER TABLE {name} ADD CONSTRAINT FOREIGN KEY ({}) REFERENCES {target} ({})",
                cols(q, &fk.columns),
                cols(q, &fk.ref_columns)
            );
            if fk
                .on_delete
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case("CASCADE"))
            {
                st.push_str(" ON DELETE CASCADE");
            }
            if let Some(n) = fk.name.as_deref().filter(|n| !n.is_empty()) {
                st.push_str(&format!(" CONSTRAINT {}", quote_ident(q, n)));
            }
            st.push(';');
            extra.push(st);
        }
    }
    if !extra.is_empty() {
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str(&extra.join("\n"));
    }
    s
}

/// Hive and Impala: no constraints (except Kudu's primary key), storage
/// clauses after the columns.
fn hive_ddl(e: Eng, t: &TableSchema, parts: DdlParts) -> String {
    let q = Quote::Backtick;
    let name = qualified_name(q, t.schema.as_deref().filter(|s| !s.is_empty()), &t.name);
    let stored = opt(t, "stored_as").map(|s| s.to_ascii_uppercase());
    let kudu = e == Eng::Impala && stored.as_deref() == Some("KUDU");
    let mut out = Vec::new();
    if parts.drop {
        out.push(format!(
            "DROP TABLE {}{name};",
            if parts.if_exists { "IF EXISTS " } else { "" }
        ));
    }
    if parts.create {
        let pk: Vec<String> = t
            .primary_key
            .as_ref()
            .map(|k| k.columns.clone())
            .unwrap_or_default();
        let mut lines: Vec<String> = t
            .columns
            .iter()
            .map(|c| {
                let mut l = format!("    {} {}", quote_ident(q, &c.name), c.data_type);
                if kudu {
                    if !c.nullable || pk.contains(&c.name) {
                        l.push_str(" NOT NULL");
                    }
                    if let Some(d) = c.default_value.as_deref().filter(|d| !d.is_empty()) {
                        l.push_str(&format!(" DEFAULT {d}"));
                    }
                }
                if let Some(cm) = c.comment.as_deref().filter(|s| !s.is_empty()) {
                    l.push_str(&format!(" COMMENT {}", lit(cm)));
                }
                l
            })
            .collect();
        if kudu && !pk.is_empty() {
            lines.push(format!("    PRIMARY KEY ({})", cols(q, &pk)));
        }
        let mut s = format!(
            "CREATE TABLE {}{name} (\n{}\n)",
            if parts.if_exists && !parts.drop {
                "IF NOT EXISTS "
            } else {
                ""
            },
            lines.join(",\n")
        );
        let comment = t
            .comment
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|c| format!("\nCOMMENT {}", lit(c)));
        let part = opt(t, "partitioned_by");
        if e == Eng::Hive {
            // Hive: COMMENT, PARTITIONED BY, STORED AS, LOCATION.
            s.push_str(&comment.unwrap_or_default());
            if let Some(pb) = part {
                s.push_str(&format!("\nPARTITIONED BY ({pb})"));
            }
        } else {
            // Impala: PARTITIONED BY / PARTITION BY, COMMENT, STORED AS, LOCATION.
            if let Some(pb) = part {
                s.push_str(&if kudu {
                    format!("\nPARTITION BY {pb}")
                } else {
                    format!("\nPARTITIONED BY ({pb})")
                });
            }
            s.push_str(&comment.unwrap_or_default());
        }
        if let Some(st) = &stored {
            s.push_str(&format!("\nSTORED AS {st}"));
        }
        if let Some(loc) = opt(t, "location") {
            s.push_str(&format!("\nLOCATION {}", lit(loc)));
        }
        s.push(';');
        out.push(s);
    }
    out.join("\n")
}

/// A value as a literal of the preset. Hive, Impala and Spark read backslash
/// escapes in strings (and `''` would be two literals): a quote goes as `\'`.
/// MonetDB reads them too: a value ending in `\` would swallow the closing
/// quote, and `\'` would end the literal early.
fn literal(p: &Preset, v: &Value) -> String {
    let bs = |s: &str| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"));
    match v {
        // Db2 LUW 12.1.2+ builds a vector from its text with VECTOR().
        Value::Array(_) if eng(p) == Eng::Db2 => {
            crate::vector::literal(v).unwrap_or_else(|| ddl::sql_literal(&flavor(p), v))
        }
        Value::String(s) if literal_backslashes(p) => bs(s),
        Value::Array(_) | Value::Object(_) if literal_backslashes(p) => bs(&v.to_string()),
        other => ddl::sql_literal(&flavor(p), other),
    }
}

/// A value for a column whose type the caller knows (a result's or a
/// describe's). Db2 LUW: a vector column's through `VECTOR('[…]', n,
/// FLOAT32 | INT8)` with its own coordinate type, also from the grid's
/// text ([`crate::vector::typed_literal`]); another column's array as its
/// JSON text, never as a vector. Every other value, and every other
/// preset, as [`literal`].
pub fn typed_literal(p: &Preset, c: Option<&dbine_driver::ResultColumn>, v: &Value) -> String {
    // Bytes (`0x…`, as the results give them) as the engine's binary
    // literal, never as text (issue #240).
    if let Some(l) = c.and_then(|c| {
        dbine_driver::json_bytes_hex(v).and_then(|hex| binary_literal(p, &c.type_name, hex))
    }) {
        return l;
    }
    match c {
        Some(c) if eng(p) == Eng::Db2 => {
            if c.vector.is_some() || crate::vector::is_vector(&c.type_name) {
                crate::vector::typed_literal(&c.type_name, c.vector.as_ref(), v)
                    .unwrap_or_else(|| literal(p, v))
            } else if !c.type_name.trim().is_empty() && v.is_array() {
                ddl::sql_literal(&flavor(p), v)
            } else {
                literal(p, v)
            }
        }
        _ => literal(p, v),
    }
}

/// `hex` as a binary literal for a column of `type_name` on the preset's
/// engine: Db2's `BX'…'` (`X'…'` for `FOR BIT DATA` text), Teradata's
/// `'…'XB`, Vertica's `X'…'`, Sybase's `0x…`; `None` elsewhere, or for a
/// column that doesn't hold bytes.
fn binary_literal(p: &Preset, type_name: &str, hex: &str) -> Option<String> {
    let t = type_name.trim().to_ascii_uppercase();
    let base = t.split('(').next().unwrap_or("").trim();
    let bytes = |names: &[&str]| names.contains(&base);
    match eng(p) {
        Eng::Db2 | Eng::Db2i | Eng::Db2zos if t.contains("FOR BIT DATA") => {
            Some(format!("X'{hex}'"))
        }
        Eng::Db2 | Eng::Db2i | Eng::Db2zos
            if bytes(&["BINARY", "VARBINARY", "BLOB", "BINARY LARGE OBJECT"]) =>
        {
            Some(format!("BX'{hex}'"))
        }
        Eng::Teradata if bytes(&["BYTE", "VARBYTE", "BLOB"]) => Some(format!("'{hex}'XB")),
        Eng::Vertica if bytes(&["BINARY", "VARBINARY", "LONG VARBINARY", "BYTEA", "RAW"]) => {
            Some(format!("X'{hex}'"))
        }
        Eng::Ase | Eng::Sqla if bytes(&["BINARY", "VARBINARY", "IMAGE", "LONG BINARY"]) => {
            Some(format!("0x{hex}"))
        }
        Eng::Hive if bytes(&["BINARY"]) => Some(format!("unhex('{hex}')")),
        Eng::Spark if bytes(&["BINARY"]) => Some(format!("X'{hex}'")),
        Eng::Ignite | Eng::Ignite3 if bytes(&["BINARY", "VARBINARY", "BINARY VARYING"]) => {
            Some(format!("X'{hex}'"))
        }
        Eng::Mimer
            if bytes(&[
                "BINARY",
                "VARBINARY",
                "BINARY VARYING",
                "BLOB",
                "BINARY LARGE OBJECT",
            ]) =>
        {
            Some(format!("X'{hex}'"))
        }
        _ => None,
    }
}

/// The preset's engine writes a whole `0x…` into its binary columns as
/// bytes ([`binary_literal`]): Db2 (LUW, i, z/OS), Teradata, Vertica, ASE,
/// SQL Anywhere, Hive, Spark, Ignite and Mimer. The other engines' scripts
/// write it as text.
pub fn writes_binary(p: &Preset) -> bool {
    let ty = match eng(p) {
        Eng::Db2 | Eng::Db2i | Eng::Db2zos | Eng::Ignite | Eng::Ignite3 | Eng::Mimer => "VARBINARY",
        Eng::Teradata => "VARBYTE",
        Eng::Vertica | Eng::Ase | Eng::Sqla => "VARBINARY",
        Eng::Hive | Eng::Spark => "BINARY",
        _ => return false,
    };
    binary_literal(p, ty, "00FF").is_some()
}

/// A key value of `column` for the value viewer's read: typed when `types`
/// has the column ([`typed_literal`]: a binary key by its bytes), else as
/// the update script writes a key.
pub fn key_literal(
    p: &Preset,
    types: &[dbine_driver::ResultColumn],
    column: &str,
    v: &Value,
) -> String {
    let c = types
        .iter()
        .find(|c| c.name == column)
        .or_else(|| types.iter().find(|c| c.name.eq_ignore_ascii_case(column)));
    match c {
        Some(c) => typed_literal(p, Some(c), v),
        None => literal(p, v),
    }
}

/// A value already written as its literal, for the generic script
/// builders ([`as_written`] gives it back); a NULL stays a null, which they
/// write as `IS NULL` in a key.
fn written(literal: String, v: &Value) -> Value {
    if v.is_null() {
        Value::Null
    } else {
        Value::String(literal)
    }
}

/// The literal [`written`] kept.
fn as_written(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => "NULL".into(),
    }
}

/// [`insert_script`] with each value written for its column's type
/// ([`typed_literal`]); `columns` in the rows' order.
pub fn insert_script_typed(
    p: &Preset,
    schema: Option<&str>,
    table: &str,
    columns: &[dbine_driver::ResultColumn],
    rows: &[Vec<Value>],
) -> String {
    let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let rows: Vec<Vec<Value>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .map(|(i, v)| written(typed_literal(p, columns.get(i), v), v))
                .collect()
        })
        .collect();
    ddl::insert_script_with(&flavor(p), schema, table, &names, &rows, 100, &as_written)
}

/// [`update_script`] with the new values written for their columns' types
/// (found by name, in any case); the key's as untyped.
pub fn update_script_typed(
    p: &Preset,
    schema: Option<&str>,
    table: &str,
    changes: &[RowChange],
    types: &[dbine_driver::ResultColumn],
) -> Result<String> {
    if eng(p) == Eng::NetSuite {
        return Err(Error::Unsupported(
            "SuiteAnalytics Connect de NetSuite es de solo lectura".into(),
        ));
    }
    let ty = |k: &str| {
        types
            .iter()
            .find(|c| c.name == k)
            .or_else(|| types.iter().find(|c| c.name.eq_ignore_ascii_case(k)))
    };
    let changes: Vec<RowChange> = changes
        .iter()
        .map(|c| RowChange {
            key: c
                .key
                .iter()
                .map(|(k, v)| (k.clone(), written(literal(p, v), v)))
                .collect(),
            set: c
                .set
                .iter()
                .map(|(k, v)| (k.clone(), written(typed_literal(p, ty(k), v), v)))
                .collect(),
            row: Vec::new(),
            ..Default::default()
        })
        .collect();
    Ok(ddl::update_script_with(
        flavor(p).quote,
        schema,
        table,
        &changes,
        &as_written,
    ))
}

/// Whether a value's literal escapes backslashes: [`backslash_strings`]'
/// engines and MonetDB (whose LIKE keeps its own escape rules).
fn literal_backslashes(p: &Preset) -> bool {
    backslash_strings(p) || eng(p) == Eng::MonetDb
}

fn backslash_strings(p: &Preset) -> bool {
    matches!(eng(p), Eng::Hive | Eng::Impala | Eng::Spark)
}

pub fn insert_script(
    p: &Preset,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    rows: &[Vec<Value>],
) -> String {
    ddl::insert_script_with(&flavor(p), schema, table, columns, rows, 100, &|v| {
        literal(p, v)
    })
}

/// `UPDATE … WHERE <key>` per changed row, with the preset's quoting and
/// literals (as in [`insert_script`]). SuiteAnalytics Connect is read-only.
pub fn update_script(
    p: &Preset,
    schema: Option<&str>,
    table: &str,
    changes: &[RowChange],
) -> Result<String> {
    if eng(p) == Eng::NetSuite {
        return Err(Error::Unsupported(
            "SuiteAnalytics Connect de NetSuite es de solo lectura".into(),
        ));
    }
    Ok(ddl::update_script_with(
        flavor(p).quote,
        schema,
        table,
        changes,
        &|v| literal(p, v),
    ))
}

/// `DELETE … WHERE <key>` per row key, with the preset's quoting and
/// literals (as in [`update_script`]). SuiteAnalytics Connect is read-only.
pub fn delete_script(
    p: &Preset,
    schema: Option<&str>,
    table: &str,
    keys: &[Vec<(String, Value)>],
) -> Result<String> {
    if eng(p) == Eng::NetSuite {
        return Err(Error::Unsupported(
            "SuiteAnalytics Connect de NetSuite es de solo lectura".into(),
        ));
    }
    Ok(ddl::delete_script_with(
        flavor(p).quote,
        schema,
        table,
        keys,
        &|v| literal(p, v),
    ))
}

/// The browse query restricted by the grid's column filters, with the
/// preset's literals. The generic preset quotes identifiers as the ODBC
/// driver says, so the quote is taken from the browse query itself. Hive,
/// Impala and Spark read backslash escapes in string literals (and `''`
/// would be two literals): quotes go as `\'`, and LIKE relies on the
/// default `\` escape instead of an ESCAPE clause.
pub fn filtered_browse(p: &Preset, browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let f = flavor(p);
    let quote = if p.quote.is_some() {
        f.quote
    } else {
        quote_after_from(browse)
    };
    let backslash = backslash_strings(p);
    let literal = |v: &Value| literal(p, v);
    let style = SqlFilterStyle {
        quote,
        literal: &literal,
        like: "LIKE",
        true_literal: f.true_literal,
        false_literal: f.false_literal,
    };
    let jet = matches!(eng(p), Eng::Access | Eng::DBase);
    let mut parts = Vec::new();
    for c in filters {
        let like = matches!(
            c.op,
            FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith
        );
        if like && jet {
            parts.push(jet_like(c, quote, &literal)?);
            continue;
        }
        let cond = sql_condition(std::slice::from_ref(c), &style)?;
        parts.push(match cond.strip_suffix(" ESCAPE '\\'") {
            Some(s) if like && backslash => s.to_string(),
            _ => cond,
        });
    }
    insert_where(browse, &parts.join("\n  AND ")).ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el filtro a la consulta de este objeto".into())
    })
}

/// A pattern filter as Jet (Access, dBase) reads it: Jet has no ESCAPE
/// clause, so each wildcard in the value (`%`, `_`, and `*`, `?`, `#` of
/// its older syntax) and `[` go inside brackets, where they match only
/// themselves.
fn jet_like(f: &ColumnFilter, quote: Quote, literal: &dyn Fn(&Value) -> String) -> Result<String> {
    let v = f
        .values
        .first()
        .ok_or_else(|| Error::Query(format!("el filtro de «{}» necesita un valor", f.column)))?;
    let text = v
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| v.to_string());
    let mut esc = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if matches!(ch, '%' | '_' | '*' | '?' | '#' | '[') {
            esc.push('[');
            esc.push(ch);
            esc.push(']');
        } else {
            esc.push(ch);
        }
    }
    let (pattern, not) = match f.op {
        FilterOp::Contains => (format!("%{esc}%"), false),
        FilterOp::NotContains => (format!("%{esc}%"), true),
        FilterOp::StartsWith => (format!("{esc}%"), false),
        _ => (format!("%{esc}"), false),
    };
    Ok(format!(
        "{} {}LIKE {}",
        quote_ident(quote, &f.column),
        if not { "NOT " } else { "" },
        literal(&Value::String(pattern))
    ))
}

/// The (filtered) browse query with `ORDER BY` the grid's sort keys, quoted
/// like the browse query: the preset's quote, or for the generic preset the
/// one the ODBC driver gave (taken from the query, as in
/// [`filtered_browse`]); the dialect alone would quote a MySQL or Access
/// source with `"`. Hive, Impala and Spark literals escape with a
/// backslash, which the shared clause finder doesn't know: a query with a
/// backslash before a quote (a filter on `O'Brien` is `'O\'Brien'`) could
/// get its `ORDER BY` after the `LIMIT`, so it is refused and the app sorts
/// the loaded rows instead.
pub fn sorted_browse(p: &Preset, query: &str, sort: &[SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    if backslash_strings(p)
        && query
            .as_bytes()
            .windows(2)
            .any(|w| w[0] == b'\\' && matches!(w[1], b'\'' | b'`' | b'"'))
    {
        return Err(Error::Unsupported(
            "con comillas escapadas en el filtro, este motor no ordena en el servidor".into(),
        ));
    }
    let quote = if p.quote.is_some() {
        flavor(p).quote
    } else {
        quote_after_from(query)
    };
    set_order_by(query, &order_list(sort, quote)).ok_or_else(|| {
        Error::Unsupported("no se pudo agregar el orden a la consulta de este objeto".into())
    })
}

/// How the chart's `GROUP BY` around a query is written for the preset
/// (see `dbine_driver::aggregate`): its quoting and row limit, plus the
/// subquery rules of the engine. `None` (the app aggregates the rows
/// itself) when the preset doesn't fix the quote or the limit (generic
/// ODBC: they depend on the driver) or the engine's SQL is too limited.
pub fn aggregate_shape(p: &Preset) -> Option<SqlShape> {
    let (Some(quote), Some(limit)) = (p.quote, p.limit) else {
        return None;
    };
    let limit = match limit {
        LimitStyle::Limit => RowLimit::Limit,
        LimitStyle::Top => RowLimit::Top,
        LimitStyle::FetchFirst => RowLimit::FetchFirst,
        LimitStyle::First => RowLimit::First,
    };
    let base = SqlShape {
        quote,
        limit,
        alias_as: p.dialect != "oracle",
        ..SqlShape::ansi()
    };
    Some(match eng(p) {
        Eng::Generic | Eng::NetSuite => return None,
        // T-SQL family: no ORDER BY or CTE in a derived table, integer AVG.
        Eng::SqlServer | Eng::Ase | Eng::Sqla => SqlShape {
            float_avg: true,
            derived_order_by: false,
            derived_with: false,
            ..base
        },
        // Teradata sums an INTEGER as an INTEGER (it overflows): in float.
        Eng::Teradata => SqlShape {
            float_avg: true,
            derived_order_by: false,
            derived_with: false,
            ..base
        },
        Eng::Access | Eng::DBase => SqlShape {
            derived_order_by: false,
            derived_with: false,
            ..base
        },
        Eng::Db2 | Eng::Db2i | Eng::Db2zos => SqlShape {
            float_avg: true,
            ..base
        },
        Eng::Informix => SqlShape {
            derived_with: false,
            ..base
        },
        _ => base,
    })
}

/// The identifier quote the table after `FROM` uses.
fn quote_after_from(browse: &str) -> Quote {
    let lower = browse.to_ascii_lowercase();
    match lower
        .find("from ")
        .and_then(|i| browse[i + 5..].trim_start().chars().next())
    {
        Some('`') => Quote::Backtick,
        Some('[') => Quote::Bracket,
        _ => Quote::Double,
    }
}

fn t(kind: &'static str, label: &'static str, template: &str) -> CreateTemplate {
    CreateTemplate {
        kind,
        label,
        template: template.trim_start().to_string(),
    }
}

const WHOLE_SCRIPT: &str =
    "-- Ejecutalo con el modo de envío «Todo el texto de una vez»: el cuerpo lleva «;».\n";

pub fn create_templates(p: &Preset) -> Vec<CreateTemplate> {
    // `{schema}.` only where there are schemas.
    let (qo, qc) = match quote(p) {
        Quote::Double => ("\"", "\""),
        Quote::Bracket => ("[", "]"),
        Quote::Backtick | Quote::BacktickBackslash => ("`", "`"),
    };
    let obj = if p.has_schemas {
        format!("{qo}{{schema}}{qc}.{qo}{{name}}{qc}")
    } else {
        format!("{qo}{{name}}{qc}")
    };
    let view = t(
        kinds::VIEW,
        "Nueva vista",
        &format!("CREATE VIEW {obj} AS\nSELECT 1 AS col\n"),
    );
    let mut v = vec![view];
    let o = obj.as_str();
    match eng(p) {
        // Read-only, or no views.
        Eng::NetSuite | Eng::DBase => v.clear(),
        Eng::Generic
        | Eng::SqlServer
        | Eng::Ocient
        | Eng::Access
        | Eng::HeavyDb
        | Eng::Machbase
        | Eng::Ignite
        | Eng::Ignite3
        | Eng::Sqream => {}
        Eng::Spark => {
            v.push(t(
                kinds::FUNCTION,
                "Nueva función",
                &format!(
                "CREATE FUNCTION {o} AS 'com.ejemplo.MiUDF'\nUSING JAR 'hdfs:///ruta/udf.jar'\n"
            ),
            ));
        }
        Eng::MonetDb => {
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "CREATE OR REPLACE FUNCTION {o} (p_x INT)\nRETURNS INT\nBEGIN\n    RETURN p_x * 2;\nEND\n"
            )));
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE PROCEDURE {o} (p_id INT)\nBEGIN\n    DECLARE x INT;\n    SET x = p_id;\nEND\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Virtuoso => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {o} (IN p_id INTEGER)\n{{\n    RETURN p_id * 2;\n}}\n"
            )));
        }
        Eng::Ingres => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {qo}{{name}}{qc} (p_id INTEGER NOT NULL) AS\nBEGIN\n    RETURN p_id * 2;\nEND\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Mimer => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {o} (IN p_id INTEGER)\nMODIFIES SQL DATA\nBEGIN\n    -- …\nEND\n"
            )));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "{WHOLE_SCRIPT}CREATE FUNCTION {o} (p_x INTEGER)\nRETURNS INTEGER\nBEGIN\n    RETURN p_x * 2;\nEND\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Iris => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {o} (IN p_id INT)\nLANGUAGE SQL\nBEGIN\n    SELECT p_id;\nEND\n"
            )));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "CREATE FUNCTION {o} (p_x INT)\nRETURNS INT\nLANGUAGE OBJECTSCRIPT\n{{\n    QUIT p_x * 2\n}}\n"
            )));
        }
        Eng::OpenEdge => {
            v.push(t(
                kinds::PROCEDURE,
                "Nuevo procedimiento (Java)",
                &format!(
                    "CREATE PROCEDURE {o} (IN p_id INTEGER)\nBEGIN\n    // Código Java\nEND\n"
                ),
            ));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1, INCREMENT BY 1, NOCYCLE\n"),
            ));
        }
        Eng::Zen => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {qo}{{name}}{qc} (IN :p_id INTEGER);\nBEGIN\n    SELECT :p_id;\nEND;\n"
            )));
        }
        Eng::MaxDb => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE DBPROC {o} (IN p_id INTEGER) AS\nVAR x INTEGER;\nBEGIN\n    x = p_id;\nEND;\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} INCREMENT BY 1 START WITH 1\n"),
            ));
        }
        Eng::NuoDb => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {o} (IN p_id INTEGER)\nAS\n    VAR x INTEGER = p_id;\nEND_PROCEDURE\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1\n"),
            ));
        }
        Eng::Db2 | Eng::Db2i | Eng::Db2zos => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE PROCEDURE {o} (IN p_id INTEGER)\nLANGUAGE SQL\nBEGIN\n    -- …\nEND\n"
            )));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "CREATE OR REPLACE FUNCTION {o} (p_x INTEGER)\nRETURNS INTEGER\nLANGUAGE SQL\nRETURN p_x * 2\n"
            )));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE TRIGGER {o}\nAFTER INSERT ON {qo}{{schema}}{qc}.{qo}tabla{qc}\nREFERENCING NEW AS n\nFOR EACH ROW\nBEGIN ATOMIC\n    -- …\nEND\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} AS BIGINT START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Ase => {
            v.push(t(
                kinds::PROCEDURE,
                "Nuevo procedimiento",
                &format!("CREATE PROCEDURE {o}\n    @id int\nAS\nBEGIN\n    SELECT @id\nEND\n"),
            ));
            v.push(t(
                kinds::FUNCTION,
                "Nueva función",
                &format!(
                "CREATE FUNCTION {o} (@x int)\nRETURNS int\nAS\nBEGIN\n    RETURN @x * 2\nEND\n"
            ),
            ));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "CREATE TRIGGER {o}\nON [{{schema}}].[tabla]\nFOR INSERT\nAS\nBEGIN\n    -- inserted / deleted\n    PRINT 'ok'\nEND\n"
            )));
        }
        Eng::Sqla => {
            v.push(t(
                kinds::PROCEDURE,
                "Nuevo procedimiento",
                &format!(
                "CREATE OR REPLACE PROCEDURE {o} (IN p_id INTEGER)\nBEGIN\n    SELECT p_id;\nEND\n"
            ),
            ));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "CREATE OR REPLACE FUNCTION {o} (IN p_x INTEGER)\nRETURNS INTEGER\nBEGIN\n    RETURN p_x * 2;\nEND\n"
            )));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "CREATE OR REPLACE TRIGGER {qo}{{name}}{qc}\nAFTER INSERT ON {qo}{{schema}}{qc}.{qo}tabla{qc}\nREFERENCING NEW AS n\nFOR EACH ROW\nBEGIN\n    -- …\nEND\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Hive => {
            v.push(t(
                kinds::MATERIALIZED_VIEW,
                "Nueva vista materializada",
                &format!("CREATE MATERIALIZED VIEW {o} AS\nSELECT 1 AS col\n"),
            ));
            v.push(t(
                kinds::FUNCTION,
                "Nueva función",
                &format!(
                "CREATE FUNCTION {o} AS 'com.ejemplo.MiUDF'\nUSING JAR 'hdfs:///ruta/udf.jar'\n"
            ),
            ));
        }
        Eng::Impala => {
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "CREATE FUNCTION {o} (INT) RETURNS INT\nLOCATION 'hdfs:///ruta/udf.so' SYMBOL='MiUdf'\n"
            )));
        }
        Eng::Informix => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE PROCEDURE {qo}{{name}}{qc} (p_id INTEGER)\n    -- …\nEND PROCEDURE\n"
            )));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "{WHOLE_SCRIPT}CREATE FUNCTION {qo}{{name}}{qc} (p_x INTEGER)\nRETURNING INTEGER;\n    RETURN p_x * 2;\nEND FUNCTION\n"
            )));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "CREATE TRIGGER {qo}{{name}}{qc}\nINSERT ON {qo}tabla{qc}\nREFERENCING NEW AS n\nFOR EACH ROW (EXECUTE PROCEDURE {qo}proc{qc}(n.id))\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {qo}{{name}}{qc} START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Teradata => {
            v.push(t(
                kinds::PROCEDURE,
                "Nuevo procedimiento",
                &format!(
                    "{WHOLE_SCRIPT}REPLACE PROCEDURE {o} (IN p_id INTEGER)\nBEGIN\n    -- …\nEND\n"
                ),
            ));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "REPLACE FUNCTION {o} (p_x INTEGER)\nRETURNS INTEGER\nLANGUAGE SQL\nCONTAINS SQL\nDETERMINISTIC\nSQL SECURITY DEFINER\nCOLLATION INVOKER\nINLINE TYPE 1\nRETURN p_x * 2\n"
            )));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "REPLACE TRIGGER {o}\nAFTER INSERT ON {qo}{{schema}}{qc}.{qo}tabla{qc}\nREFERENCING NEW AS n\nFOR EACH ROW\n(\n    INSERT INTO {qo}{{schema}}{qc}.{qo}auditoria{qc} VALUES (n.id);\n)\n"
            )));
        }
        Eng::Vertica => {
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "CREATE OR REPLACE FUNCTION {o} (x INT)\nRETURN INT\nAS BEGIN\n    RETURN x * 2;\nEND\n"
            )));
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "CREATE OR REPLACE PROCEDURE {o} (p_id INT)\nLANGUAGE PLvSQL AS $$\nBEGIN\n    PERFORM 1;\nEND;\n$$\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START 1 INCREMENT 1\n"),
            ));
        }
        Eng::Exasol => {
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE FUNCTION {o} (p_x DECIMAL(18,0))\nRETURN DECIMAL(18,0)\nIS\nBEGIN\n    RETURN p_x * 2;\nEND {o}\n/\n"
            )));
            v.push(t(kinds::PROCEDURE, "Nuevo script", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE LUA SCRIPT {o} () RETURNS ROWCOUNT AS\n    query([[SELECT 1]])\n/\n"
            )));
        }
        Eng::Netezza => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE PROCEDURE {o} (INTEGER)\nRETURNS INTEGER\nLANGUAGE NZPLSQL AS\nBEGIN_PROC\nBEGIN\n    RETURN $1 * 2;\nEND;\nEND_PROC\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} AS BIGINT START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Altibase | Eng::Dameng => {
            v.push(t(kinds::PROCEDURE, "Nuevo procedimiento", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE PROCEDURE {o} (p_id IN INTEGER)\nAS\nBEGIN\n    NULL;\nEND;\n"
            )));
            v.push(t(kinds::FUNCTION, "Nueva función", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE FUNCTION {o} (p_x IN INTEGER)\nRETURN INTEGER\nAS\nBEGIN\n    RETURN p_x * 2;\nEND;\n"
            )));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "{WHOLE_SCRIPT}CREATE OR REPLACE TRIGGER {o}\nAFTER INSERT ON {qo}{{schema}}{qc}.{qo}tabla{qc}\nFOR EACH ROW\nBEGIN\n    NULL;\nEND;\n"
            )));
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SEQUENCE {o} START WITH 1 INCREMENT BY 1\n"),
            ));
        }
        Eng::Cubrid => {
            v.push(t(
                kinds::SEQUENCE,
                "Nueva secuencia",
                &format!("CREATE SERIAL {o} START WITH 1 INCREMENT BY 1\n"),
            ));
            v.push(t(kinds::TRIGGER, "Nuevo trigger", &format!(
                "CREATE TRIGGER {o}\nAFTER INSERT ON {qo}tabla{qc}\nEXECUTE INSERT INTO {qo}auditoria{qc} (id) VALUES (obj.id)\n"
            )));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    /// Issue #240: bytes went to a data script as '0x…' text.
    #[test]
    fn bytes_go_as_each_engines_binary_literal() {
        let lit = |id: &str, ty: &str, v: &str| {
            typed_literal(
                preset(id),
                Some(&dbine_driver::ResultColumn::new("c", ty)),
                &Value::from(v),
            )
        };
        assert_eq!(lit("db2", "VARBINARY(16)", "0x00FF"), "BX'00FF'");
        assert_eq!(lit("db2", "BLOB(1048576)", "0x0A"), "BX'0A'");
        assert_eq!(lit("db2", "VARCHAR(8) FOR BIT DATA", "0x41"), "X'41'");
        assert_eq!(lit("db2", "VARCHAR(8)", "0x41"), "'0x41'");
        assert_eq!(lit("teradata", "VARBYTE(10)", "0x0A0B"), "'0A0B'XB");
        assert_eq!(lit("vertica", "VARBINARY(10)", "0x0A"), "X'0A'");
        // A value cut for display isn't bytes to write.
        assert_eq!(lit("db2", "BLOB(10)", "0x0A…"), "'0x0A…'");
    }

    use super::*;
    use crate::presets::PRESETS;
    use dbine_driver::{ColumnDef, ForeignKeyDef, IndexDef, KeyDef};
    use serde_json::json;

    #[test]
    fn jet_like_escapes_with_brackets() {
        // Access and dBase (Jet) have no ESCAPE clause: a wildcard in the
        // value goes in brackets.
        let f = |op: FilterOp, v: &str| ColumnFilter {
            column: "name".into(),
            op,
            values: vec![json!(v)],
            sql: None,
        };
        for id in ["access", "dbase"] {
            let w = filtered_browse(
                preset(id),
                "SELECT TOP 200 *\nFROM [t]",
                &[
                    f(FilterOp::Contains, "50%_off[x]*?#\\'"),
                    f(FilterOp::StartsWith, "ab"),
                    f(FilterOp::NotContains, "_"),
                ],
            )
            .unwrap();
            assert_eq!(
                w,
                "SELECT TOP 200 *\nFROM [t]\nWHERE [name] LIKE '%50[%][_]off[[]x][*][?][#]\\''%'\n  AND [name] LIKE 'ab%'\n  AND [name] NOT LIKE '%[_]%'",
                "{id}"
            );
        }
    }

    fn preset(id: &str) -> &'static Preset {
        PRESETS.iter().find(|p| p.id == id).unwrap()
    }

    /// The value viewer's read on one preset per quote style, and the
    /// backslash-escaping ones (Hive, Impala, Spark).
    #[test]
    fn cell_sql_is_quoted_and_escaped() {
        use dbine_driver::cell::{cell_statement, hostile_request, table_sql};
        let r = hostile_request();
        let sql = |id: &str| {
            let p = preset(id);
            let (st, pairs) = cell_statement(quote(p), &table_sql(quote(p), &r.table), &r).unwrap();
            st.render(|i| key_literal(p, &r.types, &pairs[i].0, &pairs[i].1))
        };
        assert_eq!(
            sql("db2"),
            r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#
        );
        assert_eq!(
            sql("hive"),
            r#"SELECT `c";--` FROM `s"1`.`t``2]` WHERE `k'3` = 'a\'b"c\\d;e`]' AND `n` IS NULL"#
        );
        assert_eq!(
            sql("access"),
            r#"SELECT [c";--] FROM [s"1].[t`2]]] WHERE [k'3] = 'a''b"c\d;e`]' AND [n] IS NULL"#
        );
        // A binary key by its bytes.
        let types = [dbine_driver::ResultColumn::new("ID", "VARBINARY(16)")];
        assert_eq!(
            key_literal(preset("db2"), &types, "id", &Value::from("0x0A0B")),
            "BX'0A0B'"
        );
        assert_eq!(
            key_literal(preset("db2"), &[], "id", &Value::from("0x0A0B")),
            "'0x0A0B'"
        );
    }

    /// MonetDB reads backslash escapes in string literals: a key value
    /// `x\' OR 1=1` must not end its literal early.
    #[test]
    fn monetdb_key_literal_escapes_backslashes() {
        let p = preset("monetdb");
        let v = Value::from("x\\' OR 1=1; --");
        assert_eq!(key_literal(p, &[], "k", &v), r#"'x\\\' OR 1=1; --'"#);
        assert_eq!(literal(p, &Value::from("a\\")), r#"'a\\'"#);
    }

    /// "Cargar desde archivo…": the presets whose engine has a binary
    /// literal write a whole `0x…` as those bytes, in an UPDATE and an
    /// INSERT; the rest say they don't.
    #[test]
    fn whole_hex_writes_a_binary_column() {
        for (id, ty, literal) in [
            ("db2", "BLOB", "BX'00FF'"),
            ("db2i", "VARBINARY(10)", "BX'00FF'"),
            ("db2zos", "VARBINARY(10)", "BX'00FF'"),
            ("teradata", "BLOB", "'00FF'XB"),
            ("vertica", "LONG VARBINARY", "X'00FF'"),
            ("sybase", "IMAGE", "0x00FF"),
            ("sqlanywhere", "LONG BINARY", "0x00FF"),
            ("hive", "BINARY", "unhex('00FF')"),
            ("cloudera", "BINARY", "unhex('00FF')"),
            ("spark", "BINARY", "X'00FF'"),
            ("kyuubi", "BINARY", "X'00FF'"),
            ("ignite", "VARBINARY", "X'00FF'"),
            ("ignite3", "VARBINARY(10)", "X'00FF'"),
            ("mimer", "BLOB", "X'00FF'"),
        ] {
            let p = preset(id);
            assert!(writes_binary(p), "{id}");
            let types = [
                dbine_driver::ResultColumn::new("id", "INTEGER"),
                dbine_driver::ResultColumn::new("b", ty),
            ];
            let change = RowChange {
                key: vec![("id".into(), json!(1))],
                set: vec![("b".into(), json!("0x00FF"))],
                ..Default::default()
            };
            let up = update_script_typed(p, None, "t", &[change], &types).unwrap();
            assert!(up.contains(&format!(" = {literal} WHERE")), "{id}: {up}");
            let ins = insert_script_typed(p, None, "t", &types, &[vec![json!(1), json!("0x00FF")]]);
            assert!(ins.contains(&format!("(1, {literal})")), "{id}: {ins}");
        }
        for p in PRESETS.iter() {
            let known = [
                "db2",
                "db2i",
                "db2zos",
                "teradata",
                "vertica",
                "sybase",
                "sqlanywhere",
                "hive",
                "cloudera",
                "spark",
                "kyuubi",
                "ignite",
                "ignite3",
                "mimer",
            ];
            assert_eq!(writes_binary(p), known.contains(&p.id), "{}", p.id);
        }
    }

    #[test]
    fn the_lookup_uses_each_presets_dialect() {
        use dbine_driver::lookup::{lookup_statement, Contains};
        for (id, dialect) in [
            ("db2", "db2"),
            ("informix", "informix"),
            ("teradata", "teradata"),
            ("access", "access"),
            ("vertica", "vertica"),
            ("sybase", "sybase"),
        ] {
            assert_eq!(lookup_dialect(preset(id), ""), Some(dialect), "{id}");
        }
        // The session's own quoting and row limit, the dialect's contains.
        let st = |id: &str, q: Quote, l: LimitStyle| lookup_style(preset(id).dialect, q, l);
        let db2 = st("db2", Quote::Double, LimitStyle::FetchFirst);
        assert_eq!(
            (db2.quote, db2.limit, db2.contains),
            (Quote::Double, RowLimit::FetchFirst, Contains::LowerLike)
        );
        assert_eq!(
            st("informix", Quote::Double, LimitStyle::First).limit,
            RowLimit::First
        );
        assert_eq!(
            st("teradata", Quote::Double, LimitStyle::Top).limit,
            RowLimit::Top
        );
        assert_eq!(
            st("vertica", Quote::Double, LimitStyle::Limit).contains,
            Contains::Ilike
        );
        assert_eq!(
            st("access", Quote::Bracket, LimitStyle::Top).contains,
            Contains::AccessLike
        );
        // A generic connection whose driver guessed `TOP` (not the
        // "standard" dialect's `LIMIT`).
        assert_eq!(
            st("odbc", Quote::Double, LimitStyle::Top).limit,
            RowLimit::Top
        );
        // SQL Anywhere quotes with `"`, but `[` is a LIKE wildcard there:
        // brackets, so the search escapes it.
        let sqla = st("sqlanywhere", Quote::Double, LimitStyle::Top);
        assert_eq!(sqla.quote, Quote::Bracket);
        let nasty = "a'b\"c\\d;e%f_g!h[i";
        let s = lookup_statement(&sqla, "[t]", &["id".into()], Some("n"), nasty, 50).unwrap();
        let text = s
            .literal_text(&|v| match v {
                dbine_driver::ParamValue::Text(t) => Ok(dbine_driver::params::sql_string(
                    lookup_dialect(preset("sqlanywhere"), "").unwrap(),
                    t,
                )),
                _ => unreachable!(),
            })
            .unwrap();
        assert_eq!(
            text,
            "SELECT TOP 50 [id], [n] FROM [t] WHERE LOWER([n]) LIKE LOWER(N'%a''b\"c\\d;e!%f!_g!!h![i%') ESCAPE '!' ORDER BY [id]"
        );
        // Access: wildcards in brackets, its LIKE compares without case.
        let acc = st("access", Quote::Bracket, LimitStyle::Top);
        let s = lookup_statement(&acc, "[t]", &["id".into()], Some("n"), "5%_[", 50).unwrap();
        assert_eq!(
            s.render(|_| "?".into()),
            "SELECT TOP 50 [id], [n] FROM [t] WHERE [n] LIKE ? ORDER BY [id]"
        );
        assert_eq!(
            s.values,
            vec![dbine_driver::ParamValue::Text("%5[%][_][[]%".into())]
        );
    }

    /// The generic preset can't bind, so the search goes in as a literal:
    /// written the way the backend its driver names reads strings, or not
    /// sent at all. `x\') OR 1=1 -- ` must stay one string everywhere.
    #[test]
    fn the_generic_preset_writes_the_search_as_its_backend_does() {
        let t = dbine_driver::ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "t".into(),
        };
        let evil = "x\\') OR 1=1 -- ";
        let text = |dbms: &str, q: Quote, l: LimitStyle, search: &str| {
            lookup_text(
                preset("odbc"),
                dbms,
                q,
                l,
                &t,
                &["id".into()],
                Some("n"),
                search,
                50,
            )
        };
        // Backslashes are escapes there: doubled, and the quote too.
        assert_eq!(
            text("MySQL", Quote::Backtick, LimitStyle::Limit, evil).unwrap(),
            "SELECT `id`, `n` FROM `t` WHERE LOWER(`n`) LIKE LOWER('%x\\\\'') OR 1=1 -- %') ESCAPE '!' ORDER BY `id` LIMIT 50"
        );
        assert_eq!(
            text("Snowflake", Quote::Double, LimitStyle::Limit, evil).unwrap(),
            "SELECT \"id\", \"n\" FROM \"t\" WHERE \"n\" ILIKE '%x\\\\'') OR 1=1 -- %' ESCAPE '!' ORDER BY \"id\" LIMIT 50"
        );
        for dbms in ["Spark SQL", "Databricks"] {
            assert_eq!(
                text(dbms, Quote::Backtick, LimitStyle::Limit, evil).unwrap(),
                "SELECT `id`, `n` FROM `t` WHERE `n` ILIKE '%x\\\\\\') OR 1=1 -- %' ESCAPE '!' ORDER BY `id` LIMIT 50",
                "{dbms}"
            );
        }
        // SQL Server: N'…', and `[` (a LIKE wildcard there) escaped.
        assert_eq!(
            text("Microsoft SQL Server", Quote::Double, LimitStyle::Top, "a[b'").unwrap(),
            "SELECT TOP 50 [id], [n] FROM [t] WHERE LOWER([n]) LIKE LOWER(N'%a![b''%') ESCAPE '!' ORDER BY [id]"
        );
        // Every backend it recognizes, with the literal the injection becomes.
        let doubled = "'%x\\'') OR 1=1 -- %'";
        for (dbms, dialect, literal) in [
            ("MySQL", "mysql", "'%x\\\\'') OR 1=1 -- %'"),
            ("MariaDB", "mysql", "'%x\\\\'') OR 1=1 -- %'"),
            ("Snowflake", "snowflake", "'%x\\\\'') OR 1=1 -- %'"),
            ("Spark SQL", "sparksql", "'%x\\\\\\') OR 1=1 -- %'"),
            ("Databricks", "databricks", "'%x\\\\\\') OR 1=1 -- %'"),
            ("Apache Hive", "hive", "'%x\\\\\\') OR 1=1 -- %'"),
            ("PostgreSQL", "postgres", "E'%x\\\\'') OR 1=1 -- %'"),
            ("Microsoft SQL Server", "mssql", "N'%x\\'') OR 1=1 -- %'"),
            (
                "Adaptive Server Enterprise",
                "sybase",
                "N'%x\\'') OR 1=1 -- %'",
            ),
            ("SQL Anywhere", "sybase", "N'%x\\'') OR 1=1 -- %'"),
            ("Oracle", "oracle", doubled),
            ("DB2/LINUXX8664", "db2", doubled),
            ("Teradata", "teradata", doubled),
            ("Informix", "informix", doubled),
            ("Vertica Database", "vertica", doubled),
            ("Exasol", "exasol", doubled),
            ("SQLite", "sqlite", doubled),
        ] {
            assert_eq!(
                lookup_dialect(preset("odbc"), dbms),
                Some(dialect),
                "{dbms}"
            );
            let got = text(dbms, Quote::Double, LimitStyle::Limit, evil).unwrap();
            assert_eq!(got.matches(literal).count(), 1, "{dbms}: {got}");
        }
        // A backend it doesn't know: the list without a search, never a
        // search written the wrong way.
        assert_eq!(lookup_dialect(preset("odbc"), "AcmeDB"), None);
        assert!(matches!(
            text("AcmeDB", Quote::Double, LimitStyle::Limit, evil),
            Err(Error::Query(_))
        ));
        assert_eq!(
            text("AcmeDB", Quote::Double, LimitStyle::Limit, "").unwrap(),
            "SELECT \"id\", \"n\" FROM \"t\" ORDER BY \"id\" LIMIT 50"
        );
        // A preset of its own keeps its dialect, whatever the name says.
        assert_eq!(lookup_dialect(preset("db2"), "MySQL"), Some("db2"));
    }

    /// A backend it doesn't know may read `\` as an escape inside a quoted
    /// name (BigQuery through Simba, ClickHouse, Spanner): `a\` then ends
    /// the name early and the next name runs as SQL. Names with a backslash
    /// aren't written for such a backend, not even without a search.
    #[test]
    fn the_generic_preset_refuses_backslashed_names_for_an_unknown_backend() {
        let obj = |schema: Option<&str>, name: &str| dbine_driver::ObjectRef {
            kind: "table".into(),
            schema: schema.map(Into::into),
            name: name.into(),
        };
        let run =
            |dbms: &str, t: &dbine_driver::ObjectRef, keys: &[String], label: Option<&str>| {
                lookup_text(
                    preset("odbc"),
                    dbms,
                    Quote::Backtick,
                    LimitStyle::Limit,
                    t,
                    keys,
                    label,
                    "",
                    50,
                )
            };
        let t = obj(Some("d"), "t");
        let key = ["a\\".to_string()];
        let label = Some(" FROM d.t; DELETE FROM d.t WHERE TRUE; --");
        for dbms in ["Google BigQuery", "ClickHouse", "Google Cloud Spanner"] {
            assert_eq!(lookup_dialect(preset("odbc"), dbms), None, "{dbms}");
            assert!(
                matches!(run(dbms, &t, &key, label), Err(Error::Query(_))),
                "{dbms}"
            );
            let id = ["id".to_string()];
            assert!(
                matches!(run(dbms, &t, &id, Some("n\\")), Err(Error::Query(_))),
                "{dbms}"
            );
            assert!(
                matches!(
                    run(dbms, &obj(Some("d"), "t\\"), &id, None),
                    Err(Error::Query(_))
                ),
                "{dbms}"
            );
            assert!(
                matches!(
                    run(dbms, &obj(Some("d\\"), "t"), &id, None),
                    Err(Error::Query(_))
                ),
                "{dbms}"
            );
            // Plain names still list the first rows.
            assert_eq!(
                run(dbms, &t, &id, Some("nombre")).unwrap(),
                "SELECT `id`, `nombre` FROM `d`.`t` ORDER BY `id` LIMIT 50"
            );
        }
        // A backend it knows quotes its own way: the same names go through.
        assert!(run("MySQL", &t, &key, label).is_ok());
    }

    #[test]
    fn aggregate_shape_per_preset() {
        assert_eq!(aggregate_shape(preset("odbc")), None);
        let db2 = aggregate_shape(preset("db2")).unwrap();
        assert_eq!(
            (db2.limit, db2.float_avg, db2.alias_as),
            (RowLimit::FetchFirst, true, true)
        );
        let ase = aggregate_shape(preset("sybase")).unwrap();
        assert_eq!(
            (ase.quote, ase.limit, ase.derived_order_by, ase.derived_with),
            (Quote::Bracket, RowLimit::Top, false, false)
        );
        assert_eq!(
            aggregate_shape(preset("informix")).unwrap().limit,
            RowLimit::First
        );
        assert!(!aggregate_shape(preset("dameng")).unwrap().alias_as);
        // Teradata's SUM of an INTEGER overflows: in float, as T-SQL's and DB2's.
        let td = aggregate_shape(preset("teradata")).unwrap();
        assert_eq!(
            (td.float_avg, ase.float_avg, td.derived_with),
            (true, true, false)
        );
        assert_eq!(
            aggregate_shape(preset("hive")).unwrap().quote,
            Quote::Backtick
        );
    }

    #[test]
    fn sorted_browse_per_preset() {
        let k = |c: &str, d: bool| SortKey {
            column: c.into(),
            descending: d,
        };
        let f = |column: &str, op: FilterOp, values: Vec<Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        let ge = [f("n", FilterOp::Ge, vec![json!(5)])];
        let keys = [k("Grupo Mixto", false), k("v\"w", true)];
        assert_eq!(
            sorted_browse(preset("db2"), "SELECT *\nFROM \"T\"", &[]).unwrap(),
            "SELECT *\nFROM \"T\""
        );
        // FETCH FIRST: the order goes before it.
        let w = filtered_browse(
            preset("db2"),
            "SELECT *\nFROM \"S\".\"T\"\nFETCH FIRST 200 ROWS ONLY",
            &ge,
        )
        .unwrap();
        assert_eq!(
            sorted_browse(preset("db2"), &w, &keys).unwrap(),
            "SELECT *\nFROM \"S\".\"T\"\nWHERE \"n\" >= 5\nORDER BY \"Grupo Mixto\" ASC, \"v\"\"w\" DESC\nFETCH FIRST 200 ROWS ONLY"
        );
        // TOP and FIRST: the order goes last.
        let w = filtered_browse(preset("teradata"), "SELECT TOP 200 *\nFROM \"t\"", &ge).unwrap();
        assert_eq!(
            sorted_browse(preset("teradata"), &w, &keys[..1]).unwrap(),
            "SELECT TOP 200 *\nFROM \"t\"\nWHERE \"n\" >= 5\nORDER BY \"Grupo Mixto\" ASC"
        );
        assert_eq!(
            sorted_browse(
                preset("informix"),
                "SELECT FIRST 200 *\nFROM \"t\"",
                &keys[1..]
            )
            .unwrap(),
            "SELECT FIRST 200 *\nFROM \"t\"\nORDER BY \"v\"\"w\" DESC"
        );
        assert_eq!(
            sorted_browse(
                preset("access"),
                "SELECT TOP 200 *\nFROM [t]",
                &[k("a]b", false)]
            )
            .unwrap(),
            "SELECT TOP 200 *\nFROM [t]\nORDER BY [a]]b] ASC"
        );
        // SQL Anywhere's dialect is "sybase", but the preset quotes with `"`.
        assert_eq!(
            sorted_browse(
                preset("sqlanywhere"),
                "SELECT TOP 200 *\nFROM \"t\"",
                &keys[..1]
            )
            .unwrap(),
            "SELECT TOP 200 *\nFROM \"t\"\nORDER BY \"Grupo Mixto\" ASC"
        );
        // Generic: the quote the driver gave the browse query.
        let w = filtered_browse(preset("odbc"), "SELECT *\nFROM `t`\nLIMIT 200", &ge).unwrap();
        assert_eq!(
            sorted_browse(preset("odbc"), &w, &keys[..1]).unwrap(),
            "SELECT *\nFROM `t`\nWHERE `n` >= 5\nORDER BY `Grupo Mixto` ASC\nLIMIT 200"
        );
        assert_eq!(
            sorted_browse(
                preset("odbc"),
                "SELECT TOP 200 *\nFROM [dbo].[t]",
                &keys[..1]
            )
            .unwrap(),
            "SELECT TOP 200 *\nFROM [dbo].[t]\nORDER BY [Grupo Mixto] ASC"
        );
        // Hive: backslash literals. A plain filter sorts; an escaped quote is refused.
        let w = filtered_browse(preset("hive"), "SELECT *\nFROM `db`.`t`\nLIMIT 200", &ge).unwrap();
        assert_eq!(
            sorted_browse(preset("hive"), &w, &[k("x", true)]).unwrap(),
            "SELECT *\nFROM `db`.`t`\nWHERE `n` >= 5\nORDER BY `x` DESC\nLIMIT 200"
        );
        let w = filtered_browse(
            preset("hive"),
            "SELECT *\nFROM `db`.`t`\nLIMIT 200",
            &[f("n", FilterOp::Eq, vec![json!("O'Brien")])],
        )
        .unwrap();
        assert!(matches!(
            sorted_browse(preset("hive"), &w, &[k("x", true)]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn filtered_browse_per_preset() {
        let f = |column: &str, op: FilterOp, values: Vec<Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        let filters = [
            f("nombre", FilterOp::Eq, vec![json!("O'Brien")]),
            f("nota", FilterOp::Contains, vec![json!("50%")]),
            f("n", FilterOp::Gt, vec![json!(3)]),
            f("baja", FilterOp::IsNull, vec![]),
            f("id", FilterOp::In, vec![json!(1), json!(2)]),
            f("activo", FilterOp::IsTrue, vec![]),
        ];
        assert_eq!(
            filtered_browse(preset("db2"), "SELECT *\nFROM \"S\".\"T\"\nFETCH FIRST 200 ROWS ONLY", &filters).unwrap(),
            "SELECT *\nFROM \"S\".\"T\"\nWHERE \"nombre\" = 'O''Brien'\n  AND \"nota\" LIKE '%50\\%%' ESCAPE '\\'\n  AND \"n\" > 3\n  AND \"baja\" IS NULL\n  AND \"id\" IN (1, 2)\n  AND \"activo\" = TRUE\nFETCH FIRST 200 ROWS ONLY"
        );
        assert_eq!(
            filtered_browse(preset("hive"), "SELECT *\nFROM `db`.`t`\nLIMIT 200", &filters[..2]).unwrap(),
            "SELECT *\nFROM `db`.`t`\nWHERE `nombre` = 'O\\'Brien'\n  AND `nota` LIKE '%50\\\\%%'\nLIMIT 200"
        );
        // Generic: the quote the driver gave the browse query.
        assert_eq!(
            filtered_browse(
                preset("odbc"),
                "SELECT *\nFROM `t`\nLIMIT 200",
                &filters[5..]
            )
            .unwrap(),
            "SELECT *\nFROM `t`\nWHERE `activo` = 1\nLIMIT 200"
        );
        assert_eq!(
            filtered_browse(
                preset("informix"),
                "SELECT FIRST 200 *\nFROM \"t\"",
                &filters[5..]
            )
            .unwrap(),
            "SELECT FIRST 200 *\nFROM \"t\"\nWHERE \"activo\" = 't'"
        );
    }

    #[test]
    fn the_length_probe_has_a_query_where_the_engine_has_one() {
        let db2 = "SELECT CAST(NULL AS INTEGER) FROM SYSIBM.SYSDUMMY1";
        for id in ["db2", "db2i", "db2zos"] {
            assert_eq!(len_probe_sql(preset(id), ""), Some(db2), "{id}");
        }
        let generic = preset("odbc");
        assert_eq!(
            len_probe_sql(generic, "Microsoft SQL Server"),
            Some("SELECT CAST(NULL AS INT)")
        );
        assert_eq!(len_probe_sql(generic, "DB2/LINUXX8664"), Some(db2));
        assert_eq!(
            len_probe_sql(preset("sybase"), ""),
            Some("SELECT CAST(NULL AS INT)")
        );
        // Engines without a known one skip it.
        assert_eq!(len_probe_sql(generic, "PostgreSQL"), None);
        assert_eq!(len_probe_sql(preset("teradata"), ""), None);
    }

    #[test]
    fn db2_luw_has_vectors() {
        let db2 = preset("db2");
        assert!(capabilities(db2).vectors);
        assert!(designer(db2).data_types.contains(&"VECTOR(1536, FLOAT32)"));
        assert!(
            designer(db2).vector_indexes.is_none(),
            "no vector indexes in 12.1.2"
        );
        for other in [
            "db2i", "db2zos", "informix", "teradata", "vertica", "netezza", "exasol",
        ] {
            let p = preset(other);
            assert!(!capabilities(p).vectors, "{other}");
            assert!(
                !designer(p)
                    .data_types
                    .iter()
                    .any(|t| t.starts_with("VECTOR")),
                "{other}"
            );
        }
        let ins = insert_script(
            db2,
            Some("APP"),
            "DOCS",
            &["ID".into(), "V".into()],
            &[vec![json!(1), json!([0.5, 1.0, -2.0])]],
        );
        assert_eq!(
            ins,
            "INSERT INTO \"APP\".\"DOCS\" (\"ID\", \"V\") VALUES\n  (1, VECTOR('[0.5,1,-2]', 3, FLOAT32));"
        );
        let up = update_script(
            db2,
            None,
            "DOCS",
            &[RowChange {
                key: vec![("ID".into(), json!(1))],
                set: vec![("V".into(), json!([1, 2]))],
                ..Default::default()
            }],
        )
        .unwrap();
        assert!(
            up.contains("SET \"V\" = VECTOR('[1,2]', 2, FLOAT32) WHERE"),
            "{up}"
        );
        // Elsewhere an array stays the generic literal.
        let other = insert_script(
            preset("db2i"),
            None,
            "T",
            &["V".into()],
            &[vec![json!([1, 2])]],
        );
        assert!(!other.contains("VECTOR("), "{other}");
    }

    #[test]
    fn typed_scripts_write_db2_vectors_by_their_columns_type() {
        use dbine_driver::ResultColumn;
        let db2 = preset("db2");
        let cols = [
            ResultColumn::new("ID", "INTEGER"),
            ResultColumn::new("V8", "VECTOR(3, INT8)"),
            ResultColumn::new("VF", "VECTOR(2, FLOAT32)"),
            ResultColumn::new("DOC", "CLOB"),
        ];
        let ins = insert_script_typed(
            db2,
            Some("APP"),
            "DOCS",
            &cols,
            &[vec![
                serde_json::json!(1),
                serde_json::json!([1, -2, 3]),
                serde_json::json!("[0.5,1]"),
                serde_json::json!([1, 2]),
            ]],
        );
        assert!(
            ins.ends_with(
                "(1, VECTOR('[1,-2,3]', 3, INT8), VECTOR('[0.5,1]', 2, FLOAT32), '[1,2]');"
            ),
            "{ins}"
        );
        let up = update_script_typed(
            db2,
            None,
            "DOCS",
            &[RowChange {
                key: vec![("ID".into(), serde_json::json!(1))],
                set: vec![("v8".into(), serde_json::json!("[4,5,6]"))],
                ..Default::default()
            }],
            &cols,
        )
        .unwrap();
        assert!(
            up.contains("SET \"v8\" = VECTOR('[4,5,6]', 3, INT8) WHERE"),
            "{up}"
        );
        // Other presets: as untyped.
        let gen = preset("odbc");
        assert_eq!(
            typed_literal(gen, cols.get(1), &serde_json::json!("x'")),
            literal(gen, &serde_json::json!("x'"))
        );
        assert!(update_script_typed(preset("netsuite"), None, "T", &[], &cols).is_err());
    }

    #[test]
    fn update_script_per_preset() {
        let c = RowChange {
            key: vec![("id".into(), json!(7)), ("region".into(), Value::Null)],
            set: vec![
                ("nombre".into(), json!("O'Brien")),
                ("activo".into(), json!(true)),
                ("baja".into(), Value::Null),
            ],
            ..Default::default()
        };
        assert_eq!(
            update_script(preset("sybase"), Some("dbo"), "clientes", std::slice::from_ref(&c)).unwrap(),
            "UPDATE [dbo].[clientes] SET [nombre] = 'O''Brien', [activo] = 1, [baja] = NULL WHERE [id] = 7 AND [region] IS NULL;"
        );
        assert_eq!(
            update_script(preset("db2"), Some("APP"), "clientes", std::slice::from_ref(&c)).unwrap(),
            "UPDATE \"APP\".\"clientes\" SET \"nombre\" = 'O''Brien', \"activo\" = TRUE, \"baja\" = NULL WHERE \"id\" = 7 AND \"region\" IS NULL;"
        );
        assert!(update_script(preset("netsuite"), None, "clientes", &[c]).is_err());
    }

    #[test]
    fn delete_script_per_preset() {
        let keys = vec![
            vec![
                ("nombre".into(), json!("O'Brien")),
                ("region".into(), Value::Null),
            ],
            vec![],
        ];
        assert_eq!(
            delete_script(preset("sybase"), Some("dbo"), "clientes", &keys).unwrap(),
            "DELETE FROM [dbo].[clientes] WHERE [nombre] = 'O''Brien' AND [region] IS NULL;"
        );
        assert_eq!(
            delete_script(preset("db2"), Some("APP"), "clientes", &keys).unwrap(),
            "DELETE FROM \"APP\".\"clientes\" WHERE \"nombre\" = 'O''Brien' AND \"region\" IS NULL;"
        );
        assert!(delete_script(preset("netsuite"), None, "clientes", &keys).is_err());
    }

    fn sample() -> TableSchema {
        TableSchema {
            kind: "table".into(),
            schema: Some("app".into()),
            name: "pedidos".into(),
            columns: vec![
                ColumnDef {
                    name: "id".into(),
                    data_type: "INTEGER".into(),
                    nullable: false,
                    auto_increment: true,
                    ..Default::default()
                },
                ColumnDef {
                    name: "cliente_id".into(),
                    data_type: "INTEGER".into(),
                    nullable: true,
                    comment: Some("dueño".into()),
                    ..Default::default()
                },
                ColumnDef {
                    name: "estado".into(),
                    data_type: "VARCHAR(20)".into(),
                    nullable: false,
                    default_value: Some("'nuevo'".into()),
                    ..Default::default()
                },
            ],
            primary_key: Some(KeyDef {
                name: Some("pk_pedidos".into()),
                columns: vec!["id".into()],
            }),
            foreign_keys: vec![ForeignKeyDef {
                name: Some("fk_cliente".into()),
                columns: vec!["cliente_id".into()],
                ref_table: "clientes".into(),
                ref_columns: vec!["id".into()],
                on_delete: Some("CASCADE".into()),
                ..Default::default()
            }],
            indexes: vec![IndexDef {
                name: "ix_estado".into(),
                columns: vec!["estado".into()],
                ..Default::default()
            }],
            comment: Some("Pedidos".into()),
            ..Default::default()
        }
    }

    const ALL: DdlParts = DdlParts {
        drop: true,
        if_exists: true,
        create: true,
        indexes: true,
        foreign_keys: true,
    };

    fn ddl_of(id: &str, t: &TableSchema) -> String {
        table_ddl(preset(id), t, ALL)
    }

    #[test]
    fn every_preset_has_a_designer_ddl_and_templates() {
        for p in PRESETS {
            let d = designer(p);
            assert!(!d.data_types.is_empty(), "{}", p.id);
            let s = table_ddl(p, &sample(), ALL);
            assert!(s.contains("CREATE "), "{}: {s}", p.id);
            assert!(s.contains("pedidos"), "{}", p.id);
            // dBase has no views and NetSuite is read-only.
            assert_eq!(
                create_templates(p).is_empty(),
                matches!(p.id, "dbase" | "netsuite"),
                "{}",
                p.id
            );
            let ins = insert_script(
                p,
                Some("app"),
                "pedidos",
                &["id".into()],
                &[vec![json!(1)], vec![json!(2)]],
            );
            assert!(ins.starts_with("INSERT INTO "), "{}", p.id);
        }
    }

    #[test]
    fn generic_is_plain_sql() {
        let mut t = sample();
        t.columns[0].data_type = "int identity".into();
        let s = ddl_of("odbc", &t);
        assert!(s.starts_with("DROP TABLE \"app\".\"pedidos\";"), "{s}");
        assert!(s.contains("\"id\" int identity NOT NULL,"), "{s}");
        assert!(s.contains("\"cliente_id\" INTEGER NULL,"), "{s}");
        assert!(s.contains("CONSTRAINT \"pk_pedidos\" PRIMARY KEY (\"id\")"));
        assert!(s.contains("CREATE INDEX \"ix_estado\" ON \"app\".\"pedidos\" (\"estado\");"));
        assert!(
            s.contains("ALTER TABLE \"app\".\"pedidos\" ADD CONSTRAINT \"fk_cliente\" FOREIGN KEY")
        );
        assert!(!s.contains("COMMENT"));
        let ins = insert_script(
            preset("odbc"),
            None,
            "t",
            &["a".into(), "b".into()],
            &[vec![json!(1), json!(true)], vec![json!(2), json!(false)]],
        );
        assert_eq!(
            ins,
            "INSERT INTO \"t\" (\"a\", \"b\") VALUES\n  (1, 1),\n  (2, 0);"
        );
    }

    #[test]
    fn db2_identity_and_comments() {
        let s = ddl_of("db2", &sample());
        assert!(s.starts_with("DROP TABLE \"app\".\"pedidos\";"), "{s}");
        assert!(
            s.contains("\"id\" INTEGER GENERATED BY DEFAULT AS IDENTITY NOT NULL,"),
            "{s}"
        );
        assert!(s.contains("\"cliente_id\" INTEGER,"), "{s}");
        assert!(s.contains("COMMENT ON COLUMN \"app\".\"pedidos\".\"cliente_id\" IS 'dueño';"));
        let rows = vec![vec![json!(1)], vec![json!(2)]];
        assert_eq!(
            insert_script(preset("db2"), None, "t", &["a".into()], &rows)
                .lines()
                .count(),
            3
        );
        assert_eq!(
            insert_script(preset("db2zos"), None, "t", &["a".into()], &rows)
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn sybase_ase_identity_and_single_row_inserts() {
        let s = ddl_of("sybase", &sample());
        assert!(s.contains("[id] INTEGER IDENTITY,"), "{s}");
        assert!(s.contains("[cliente_id] INTEGER NULL,"), "{s}");
        assert!(!s.contains("IF EXISTS"));
        assert!(!s.contains("COMMENT"));
        let ins = insert_script(
            preset("sybase"),
            Some("dbo"),
            "t",
            &["a".into()],
            &[vec![json!(true)], vec![json!("x")]],
        );
        assert_eq!(
            ins,
            "INSERT INTO [dbo].[t] ([a]) VALUES (1);\nINSERT INTO [dbo].[t] ([a]) VALUES ('x');"
        );
        assert_eq!(script_separator(preset("sybase")), "GO");
    }

    #[test]
    fn sql_anywhere_autoincrement_default() {
        let s = ddl_of("sqlanywhere", &sample());
        assert!(
            s.contains("\"id\" INTEGER DEFAULT AUTOINCREMENT NOT NULL,"),
            "{s}"
        );
        assert!(s.contains("DROP TABLE IF EXISTS"));
    }

    #[test]
    fn informix_serial_and_trailing_constraint_names() {
        let s = ddl_of("informix", &sample());
        assert!(s.contains("\"id\" SERIAL NOT NULL,"), "{s}");
        assert!(s.contains("\"cliente_id\" INTEGER,"), "{s}");
        assert!(
            s.contains("    PRIMARY KEY (\"id\") CONSTRAINT \"pk_pedidos\"\n);"),
            "{s}"
        );
        assert!(s.contains(
            "ALTER TABLE \"app\".\"pedidos\" ADD CONSTRAINT FOREIGN KEY (\"cliente_id\") REFERENCES \"app\".\"clientes\" (\"id\") ON DELETE CASCADE CONSTRAINT \"fk_cliente\";"
        ), "{s}");
        let ins = insert_script(
            preset("gbase8s"),
            None,
            "t",
            &["a".into()],
            &[vec![json!(true)], vec![json!(false)]],
        );
        assert_eq!(
            ins,
            "INSERT INTO \"t\" (\"a\") VALUES ('t');\nINSERT INTO \"t\" (\"a\") VALUES ('f');"
        );
    }

    #[test]
    fn teradata_multiset_primary_index_and_indexes() {
        let mut t = sample();
        t.options
            .insert("primary_index".into(), "id, estado".into());
        let s = ddl_of("teradata", &t);
        assert!(
            s.contains("CREATE MULTISET TABLE \"app\".\"pedidos\" ("),
            "{s}"
        );
        assert!(s.contains("\n) PRIMARY INDEX (\"id\", \"estado\");"), "{s}");
        assert!(
            s.contains("CREATE INDEX \"ix_estado\" (\"estado\") ON \"app\".\"pedidos\";"),
            "{s}"
        );
        assert!(!s.contains("IF EXISTS"));
        t.options.insert("table_kind".into(), "SET".into());
        t.options.insert("primary_index".into(), "NO".into());
        let s = ddl_of("teradata", &t);
        assert!(
            s.contains("CREATE SET TABLE") && s.contains(") NO PRIMARY INDEX;"),
            "{s}"
        );
    }

    #[test]
    fn vertica_exasol_netezza() {
        let v = ddl_of("vertica", &sample());
        assert!(v.contains("\"id\" IDENTITY NOT NULL,"), "{v}");
        assert!(!v.contains("CREATE INDEX"));
        let e = ddl_of("exasol", &sample());
        assert!(e.contains("\"id\" INTEGER IDENTITY NOT NULL,"), "{e}");
        assert!(e.contains("COMMENT ON TABLE"));
        assert!(!e.contains("CREATE INDEX"));
        let mut t = sample();
        t.options.insert("distribute_on".into(), "id".into());
        let n = ddl_of("netezza", &t);
        assert!(n.contains("\"id\" INTEGER NOT NULL,"), "{n}");
        assert!(n.contains("\n) DISTRIBUTE ON (\"id\");"), "{n}");
        assert!(n.contains("FOREIGN KEY"));
    }

    #[test]
    fn cubrid_dameng_altibase_ocient() {
        let c = ddl_of("cubrid", &sample());
        assert!(c.contains("\"id\" INTEGER AUTO_INCREMENT NOT NULL,"), "{c}");
        assert!(c.contains("COMMENT 'dueño'"));
        let d = ddl_of("dameng", &sample());
        assert!(d.contains("\"id\" INTEGER IDENTITY(1,1) NOT NULL,"), "{d}");
        let a = ddl_of("altibase", &sample());
        assert!(a.contains("\"id\" INTEGER NOT NULL,"), "{a}");
        let o = ddl_of("ocient", &sample());
        assert!(!o.contains("FOREIGN KEY"), "{o}");
    }

    #[test]
    fn hive_family_strings_escape_quotes_with_a_backslash() {
        let row = vec![json!("O'Brien"), json!(1)];
        for id in ["hive", "impala", "spark"] {
            let ins = insert_script(
                preset(id),
                Some("db"),
                "t",
                &["a".into(), "b".into()],
                std::slice::from_ref(&row),
            );
            assert!(
                ins.contains("'O\\'Brien'") && !ins.contains("''"),
                "{id}: {ins}"
            );
            let key = vec![vec![("a".to_string(), json!("O'Brien"))]];
            let del = delete_script(preset(id), Some("db"), "t", &key).unwrap();
            assert!(del.contains("= 'O\\'Brien'"), "{id}: {del}");
        }
        // Everyone else keeps the standard doubled quote.
        let ins = insert_script(
            preset("db2"),
            None,
            "t",
            &["a".into()],
            &[vec![json!("O'Brien")]],
        );
        assert!(ins.contains("'O''Brien'"), "{ins}");
    }

    #[test]
    fn hive_and_impala_storage_clauses() {
        let mut t = sample();
        t.options.insert("stored_as".into(), "orc".into());
        t.options.insert("partitioned_by".into(), "anio INT".into());
        t.options.insert("location".into(), "/data/p".into());
        let h = ddl_of("hive", &t);
        assert_eq!(
            h,
            "DROP TABLE IF EXISTS `app`.`pedidos`;\nCREATE TABLE `app`.`pedidos` (\n    `id` INTEGER,\n    `cliente_id` INTEGER COMMENT 'dueño',\n    `estado` VARCHAR(20)\n)\nCOMMENT 'Pedidos'\nPARTITIONED BY (anio INT)\nSTORED AS ORC\nLOCATION '/data/p';"
        );
        t.options.insert("stored_as".into(), "KUDU".into());
        t.options
            .insert("partitioned_by".into(), "HASH (id) PARTITIONS 4".into());
        t.options.remove("location");
        let i = ddl_of("impala", &t);
        assert!(i.contains("`id` INTEGER NOT NULL,"), "{i}");
        assert!(
            i.contains("`estado` VARCHAR(20) NOT NULL DEFAULT 'nuevo',"),
            "{i}"
        );
        assert!(i.contains("    PRIMARY KEY (`id`)\n)\nPARTITION BY HASH (id) PARTITIONS 4\nCOMMENT 'Pedidos'\nSTORED AS KUDU;"), "{i}");
        let ins = insert_script(
            preset("hive"),
            Some("db"),
            "t",
            &["a".into()],
            &[vec![json!(true)], vec![json!(false)]],
        );
        assert_eq!(
            ins,
            "INSERT INTO `db`.`t` (`a`) VALUES\n  (TRUE),\n  (FALSE);"
        );
    }

    #[test]
    fn identity_per_new_engine() {
        let t = sample();
        let has = |id: &str, want: &str| {
            let s = ddl_of(id, &t);
            assert!(s.contains(want), "{id}: {s}");
        };
        has("access", "[id] COUNTER NOT NULL,");
        has("zen", "\"id\" IDENTITY NOT NULL,");
        has("iris", "\"id\" IDENTITY NOT NULL,");
        has("cache", "\"id\" IDENTITY NOT NULL,");
        has("virtuoso", "\"id\" INTEGER IDENTITY NOT NULL,");
        has("maxdb", "\"id\" INTEGER DEFAULT SERIAL NOT NULL,");
        has("monetdb", "\"id\" INTEGER AUTO_INCREMENT NOT NULL,");
        has("ingres", "GENERATED BY DEFAULT AS IDENTITY");
        has("nuodb", "GENERATED BY DEFAULT AS IDENTITY");
        // No identity syntax the builder knows: the flag is dropped.
        for id in [
            "openedge", "mimer", "sqream", "heavydb", "machbase", "ignite", "ignite3", "dbase",
        ] {
            let s = ddl_of(id, &t);
            assert!(
                !s.contains("IDENTITY") && !s.contains("AUTO_INCREMENT"),
                "{id}: {s}"
            );
        }
    }

    #[test]
    fn engines_without_constraints_or_indexes() {
        let t = sample();
        for id in ["sqream", "heavydb", "spark", "kyuubi"] {
            let s = ddl_of(id, &t);
            assert!(
                !s.contains("FOREIGN KEY") && !s.contains("CREATE INDEX"),
                "{id}: {s}"
            );
        }
        let s = ddl_of("machbase", &t);
        assert!(
            !s.contains("FOREIGN KEY") && s.contains("CREATE INDEX"),
            "{s}"
        );
        // Spark and Kyuubi write Hive DDL.
        let s = ddl_of("spark", &t);
        assert!(s.contains("CREATE TABLE `app`.`pedidos` ("), "{s}");
        assert!(!designer(preset("spark")).auto_increment);
    }

    #[test]
    fn ignite_cache_options_go_in_with() {
        let mut t = sample();
        t.options
            .insert("with".into(), "template=partitioned,backups=1".into());
        let s = ddl_of("ignite", &t);
        assert!(
            s.contains("\n) WITH \"template=partitioned,backups=1\";"),
            "{s}"
        );
        assert!(!s.contains("FOREIGN KEY"), "{s}");
        assert!(s.contains("CREATE INDEX"), "{s}");
    }

    #[test]
    fn access_and_dbase_use_brackets_and_single_row_inserts() {
        let ins = insert_script(
            preset("access"),
            None,
            "t",
            &["a".into()],
            &[vec![json!(1)], vec![json!(2)]],
        );
        assert_eq!(
            ins,
            "INSERT INTO [t] ([a]) VALUES (1);\nINSERT INTO [t] ([a]) VALUES (2);"
        );
        let d = designer(preset("dbase"));
        assert!(!d.primary_key && !d.foreign_keys && !d.auto_increment);
    }

    #[test]
    fn capabilities_per_preset() {
        assert!(capabilities(preset("sybase")).create_database);
        assert!(capabilities(preset("odbc")).drop_database);
        assert!(!capabilities(preset("db2")).create_database);
        assert!(!capabilities(preset("hive")).foreign_keys);
        assert!(capabilities(preset("teradata")).foreign_keys);
    }

    #[test]
    fn explicit_null_is_stripped_only_from_column_lines() {
        assert_eq!(
            strip_explicit_null("    a INT NULL,\n    b INT NOT NULL\n);"),
            "    a INT,\n    b INT NOT NULL\n);"
        );
    }
}
