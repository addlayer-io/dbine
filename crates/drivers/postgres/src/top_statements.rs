//! "Consultas costosas" from pg_stat_statements: totals since its counters
//! were last reset, for every database of the server. It keeps no plans: one
//! is estimated when asked, with the statement's values still as `$1`, which
//! `EXPLAIN (GENERIC_PLAN)` takes since PostgreSQL 16.
//!
//! The extension has to be in the database the session is on; nothing here
//! creates it. Reading other users' statements takes `pg_read_all_stats`.
//! KingbaseES calls it sys_stat_statements.
//!
//! The engines of the family with a record of their own are in
//! [`crate::top_history`].

use crate::catalog::{cell, lit};
use crate::plan::{self, StmtKind};
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::sql::{name_tokens, without_values, ScriptDialect, TokenKind};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use std::collections::HashSet;
use tokio_postgres::SimpleQueryRow;

/// Characters of a statement's text read at most.
pub(crate) const MAX_TEXT: usize = 32_000;

pub(crate) fn support(v: Variant) -> Option<TopStatementsSupport> {
    if !crate::eta::supported(v) && v != Variant::Kingbase {
        return crate::top_history::support(v);
    }
    Some(TopStatementsSupport {
        window: false,
        // Only the disk, and only with track_io_timing on.
        waits: true,
        plans: true,
        force_plan: false,
    })
}

/// The extension, and its view.
fn name(v: Variant) -> &'static str {
    match v {
        Variant::Kingbase => "sys_stat_statements",
        _ => "pg_stat_statements",
    }
}

pub(crate) fn num(r: &SimpleQueryRow, name: &str) -> Option<f64> {
    cell(r, name)?.trim().parse().ok()
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The extension's schema in this database, and its relations' columns.
struct Extension {
    schema: String,
    columns: HashSet<String>,
    has_info: bool,
}

impl Extension {
    /// The first of `names` this version has.
    fn first<'a>(&self, names: &[&'a str]) -> Option<&'a str> {
        names.iter().copied().find(|n| self.columns.contains(*n))
    }

    /// The sum over a statement's rows of the columns it has.
    fn sum(&self, columns: &[&str]) -> String {
        let has: Vec<&str> = columns
            .iter()
            .copied()
            .filter(|c| self.columns.contains(*c))
            .collect();
        if has.is_empty() {
            "NULL".into()
        } else {
            format!("sum({})", has.join(" + "))
        }
    }
}

async fn extension(s: &PgSession) -> Result<Option<Extension>> {
    let name = name(s.variant);
    let info = format!("{name}_info");
    let rows = s
        .catalog_text(&format!(
            "SELECT n.nspname::text AS schema, c.relname::text AS relation, a.attname::text AS name
               FROM pg_catalog.pg_extension e
               JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace
               JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
                AND c.relname IN ('{name}', '{info}')
               JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
              WHERE e.extname = '{name}'",
        ))
        .await?;
    let Some(schema) = rows.first().and_then(|r| cell(r, "schema")) else {
        return Ok(None);
    };
    let of = |relation: &str| -> HashSet<String> {
        rows.iter()
            .filter(|r| cell(r, "relation").as_deref() == Some(relation))
            .filter_map(|r| cell(r, "name"))
            .collect()
    };
    Ok(Some(Extension {
        schema,
        columns: of(name),
        has_info: of(&info).contains("stats_reset"),
    }))
}

fn top_sql(v: Variant, x: &Extension, opts: &TopStatementsOptions) -> String {
    let total = x
        .first(&["total_exec_time", "total_time"])
        .unwrap_or("total_time");
    let max = x
        .first(&["max_exec_time", "max_time"])
        .map_or("NULL".into(), |c| format!("max({c})"));
    let disk = x.sum(&[
        "blk_read_time",
        "blk_write_time",
        "shared_blk_read_time",
        "shared_blk_write_time",
        "local_blk_read_time",
        "local_blk_write_time",
        "temp_blk_read_time",
        "temp_blk_write_time",
    ]);
    let order = match opts.order_by {
        // It keeps no CPU time: the total is the closest.
        TopStatementsOrder::Total | TopStatementsOrder::Cpu => "total_ms",
        TopStatementsOrder::Mean => "total_ms / nullif(runs, 0)",
        TopStatementsOrder::Reads => "reads",
        TopStatementsOrder::Runs => "runs",
    };
    let filter = opts
        .database
        .as_deref()
        .filter(|d| !d.is_empty())
        .map(|d| format!(" AND d.datname = {}", lit(v, d)))
        .unwrap_or_default();
    format!(
        "SELECT t.id::text AS id, t.db::text AS db, left(t.query, {MAX_TEXT}) AS query, t.runs::text AS runs,
                t.total_ms::text AS total_ms, t.max_ms::text AS max_ms, t.row_count::text AS row_count,
                t.reads::text AS reads, t.disk_reads::text AS disk_reads, t.disk_ms::text AS disk_ms
           FROM (SELECT s.queryid AS id, d.datname AS db, min(s.query) AS query, sum(s.calls) AS runs,
                        sum({total}) AS total_ms, {max} AS max_ms, sum(s.rows) AS row_count,
                        {reads} AS reads, {disk_reads} AS disk_reads, {disk} AS disk_ms
                   FROM {schema}.{name} s
                   JOIN pg_catalog.pg_database d ON d.oid = s.dbid
                  WHERE s.queryid IS NOT NULL AND s.calls > 0{filter}
                  GROUP BY s.queryid, d.datname) t
          ORDER BY {order} DESC NULLS LAST
          LIMIT {limit}",
        reads = x.sum(&["shared_blks_hit", "shared_blks_read"]),
        disk_reads = x.sum(&["shared_blks_read"]),
        schema = quoted(&x.schema),
        name = name(v),
        limit = opts.limit(),
    )
}

pub(crate) async fn read(s: &PgSession, opts: &TopStatementsOptions) -> Result<TopStatements> {
    if let Some(support) = crate::top_history::support(s.variant) {
        return crate::top_history::read(s, support, opts).await;
    }
    let Some(mut support) = support(s.variant) else {
        return Err(Error::Unsupported(
            "este motor no informa sus consultas costosas".into(),
        ));
    };
    let mut out = TopStatements {
        source: name(s.variant).into(),
        ..Default::default()
    };
    let clock = s
        .catalog_text(
            "SELECT floor(extract(epoch FROM now()) * 1000)::bigint::text AS now,
                    current_setting('track_io_timing') AS timing",
        )
        .await?;
    let clock = clock.first();
    out.read_at = clock.and_then(|r| num(r, "now")).map(|n| n as i64);
    support.waits = clock.and_then(|r| cell(r, "timing")).as_deref() == Some("on");
    out.support = support;
    let name = name(s.variant);
    let Some(x) = extension(s).await? else {
        out.notes.push(format!(
            "Falta la extensión {name} en esta base. Se activa con shared_preload_libraries = '{name}' (pide reiniciar el servidor) y CREATE EXTENSION {name}."
        ));
        return Ok(out);
    };
    let schema = quoted(&x.schema);
    let rows = match s.catalog_text(&top_sql(s.variant, &x, opts)).await {
        Ok(rows) => rows,
        // Created but not preloaded, or no permission on the view.
        Err(Error::Query(e)) => {
            out.notes.push(format!("No se pudo leer {name} ({e})."));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    for r in &rows {
        let Some(id) = cell(r, "id") else { continue };
        let disk = num(r, "disk_ms").filter(|ms| support.waits && *ms > 0.0);
        out.statements.push(TopStatement {
            id,
            text: shown(&cell(r, "query").unwrap_or_default()),
            database: cell(r, "db"),
            runs: num(r, "runs").unwrap_or(0.0).max(0.0) as u64,
            total_ms: num(r, "total_ms").unwrap_or(0.0),
            max_ms: num(r, "max_ms"),
            rows: num(r, "row_count"),
            logical_reads: num(r, "reads"),
            physical_reads: num(r, "disk_reads"),
            waits: disk
                .map(|ms| StatementWait {
                    category: WaitCategory::Disk,
                    name: "track_io_timing".into(),
                    ms,
                })
                .into_iter()
                .collect(),
            ..Default::default()
        });
    }
    // Others' statements come without id nor text.
    let hidden = format!("SELECT count(*)::text AS n FROM {schema}.{name} WHERE queryid IS NULL");
    if let Ok(rows) = s.catalog_text(&hidden).await {
        if rows.first().and_then(|r| num(r, "n")).unwrap_or(0.0) > 0.0 {
            out.notes.push(
                "Hay consultas de otros usuarios que no se muestran: hace falta el rol pg_read_all_stats."
                    .into(),
            );
        }
    }
    // Their other optimizer, on by default, hands over plans without the
    // queryid, and the extension skips those.
    if matches!(
        s.variant,
        Variant::Greenplum | Variant::Greengage | Variant::Cloudberry
    ) {
        let orca = "SELECT pg_catalog.current_setting('optimizer') AS optimizer";
        if let Ok(rows) = s.catalog_text(orca).await {
            if rows.first().and_then(|r| cell(r, "optimizer")).as_deref() == Some("on") {
                out.notes.push(
                    "Faltan las consultas que planifica GPORCA (optimizer = on, el valor de fábrica): pg_stat_statements solo cuenta las del otro optimizador y las sentencias de definición."
                        .into(),
                );
            }
        }
    }
    if x.has_info {
        let reset = format!(
            "SELECT floor(extract(epoch FROM stats_reset) * 1000)::bigint::text AS at FROM {schema}.{name}_info"
        );
        if let Ok(rows) = s.catalog_text(&reset).await {
            out.counters_since = rows.first().and_then(|r| num(r, "at")).map(|n| n as i64);
            out.since = out.counters_since;
        }
    }
    Ok(out)
}

/// A statement without the mark DBine puts on the read of its columns: the
/// engine counts both as one and may keep the marked text.
pub(crate) fn own_text(query: &str) -> &str {
    let mark = crate::script::DESCRIBE.trim_end();
    let query = query.trim();
    query.strip_prefix(mark).unwrap_or(query).trim_start()
}

/// The text to show. The extension replaces the values of queries and DML,
/// but keeps other statements as they were written, passwords included.
pub(crate) fn shown(query: &str) -> String {
    let query = own_text(query);
    let written = plan::classify(query) == StmtKind::Other
        || name_tokens(query, &crate::script::DIALECT)
            .iter()
            .any(|t| t.kind == TokenKind::String);
    if written {
        without_values(query, &crate::script::DIALECT)
    } else {
        query.to_string()
    }
}

/// Whether the server can only read `stmt` as one statement, whatever its
/// lexer makes of the quotes and the comments.
pub(crate) fn surely_one(stmt: &str) -> bool {
    !stmt.contains(';')
}

/// The functions of other users that planning `stmt` could run, with the
/// login of whoever asks for the plan: those it names, and those behind the
/// views, types, operators, constraints, indexes and policies it uses. A
/// superuser's or one's own are trusted. The server's functions that run a
/// query handed to them count too.
const FOREIGN_FUNCTIONS: &str = "
WITH RECURSIVE obj(c, o) AS (
  SELECT x.c, x.o FROM (
    SELECT 'pg_catalog.pg_class'::pg_catalog.regclass::oid AS c, oid AS o
      FROM pg_catalog.pg_class WHERE relname::text = ANY($1)
    UNION ALL
    SELECT 'pg_catalog.pg_type'::pg_catalog.regclass::oid, oid
      FROM pg_catalog.pg_type WHERE typname::text = ANY($1)
    UNION ALL
    SELECT 'pg_catalog.pg_proc'::pg_catalog.regclass::oid, oid
      FROM pg_catalog.pg_proc WHERE proname::text = ANY($1)
    UNION ALL
    SELECT 'pg_catalog.pg_operator'::pg_catalog.regclass::oid, oid
      FROM pg_catalog.pg_operator
     WHERE oid >= 16384 AND pg_catalog.strpos($2, oprname::text) > 0
  ) x
  UNION
  SELECT n.c, n.o FROM obj, LATERAL (
    SELECT d.refclassid AS c, d.refobjid AS o
      FROM pg_catalog.pg_depend d
     WHERE d.classid = obj.c AND d.objid = obj.o
       AND d.refclassid IN ('pg_catalog.pg_class'::pg_catalog.regclass,
                            'pg_catalog.pg_type'::pg_catalog.regclass,
                            'pg_catalog.pg_proc'::pg_catalog.regclass,
                            'pg_catalog.pg_operator'::pg_catalog.regclass)
    UNION ALL
    SELECT d.classid, d.objid
      FROM pg_catalog.pg_depend d
     WHERE d.refclassid = obj.c AND d.refobjid = obj.o
       AND d.deptype NOT IN ('n', 'e', 'x')
       AND d.classid IN ('pg_catalog.pg_class'::pg_catalog.regclass,
                         'pg_catalog.pg_rewrite'::pg_catalog.regclass,
                         'pg_catalog.pg_constraint'::pg_catalog.regclass,
                         'pg_catalog.pg_attrdef'::pg_catalog.regclass,
                         'pg_catalog.pg_policy'::pg_catalog.regclass,
                         'pg_catalog.pg_statistic_ext'::pg_catalog.regclass)
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint k
                        WHERE d.classid = 'pg_catalog.pg_constraint'::pg_catalog.regclass
                          AND k.oid = d.objid AND k.contype = 'f')
  ) n
)
SELECT p.proname::text
  FROM obj
  JOIN pg_catalog.pg_proc p ON p.oid = obj.o
  JOIN pg_catalog.pg_roles r ON r.oid = p.proowner
 WHERE obj.c = 'pg_catalog.pg_proc'::pg_catalog.regclass
   AND ((NOT r.rolsuper AND r.rolname <> current_user)
        OR p.proname::text ~ '^(table|query|cursor|schema|database)_to_xml')
 LIMIT 1";

/// The names a statement uses, as the catalog has them.
fn names_in(stmt: &str, dialect: &ScriptDialect) -> Vec<String> {
    let mut names: Vec<String> = name_tokens(stmt, dialect)
        .iter()
        .filter(|t| t.kind == TokenKind::Name)
        .map(|t| {
            let raw = &stmt[t.start..t.end];
            match raw.strip_prefix('"') {
                Some(quoted) => quoted
                    .strip_suffix('"')
                    .unwrap_or(quoted)
                    .replace("\"\"", "\""),
                None => raw.to_lowercase(),
            }
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Refuses a statement whose plan could run another user's function.
async fn check_functions(s: &PgSession, stmt: &str) -> Result<()> {
    let escaped = stmt.to_lowercase().contains("u&\"");
    let names = names_in(stmt, &s.dialect());
    let found = s
        .client
        .query(FOREIGN_FUNCTIONS, &[&names, &stmt])
        .await
        .map_err(crate::err)?;
    let function = match found.first() {
        Some(row) => row.get::<_, String>(0),
        None if escaped => "U&\"…\"".into(),
        None => return Ok(()),
    };
    Err(Error::Unsupported(format!(
        "estimar el plan podría ejecutar la función «{function}», que la consulta usa y no es tuya: abrila en el editor y revisala antes"
    )))
}

pub(crate) fn gone() -> Error {
    Error::Query("el servidor ya no guarda esa consulta o su plan".into())
}

/// Whether the statement still has a value replaced by `$n`.
pub(crate) fn has_params(sql: &str) -> bool {
    let b = sql.as_bytes();
    (1..b.len()).any(|i| {
        b[i - 1] == b'$'
            && b[i].is_ascii_digit()
            && (i < 2 || !(b[i - 2].is_ascii_alphanumeric() || matches!(b[i - 2], b'_' | b'$')))
    })
}

/// The statement as the engine would plan it now. Another user may have
/// written it, so this only runs when the user asks for the plan, takes one
/// query or DML statement that calls nobody else's functions, and goes in a
/// read-only transaction that is rolled back. The server says it's one:
/// how it reads quotes and comments depends on its settings, and a second
/// statement could end the transaction.
pub(crate) async fn plan(s: &PgSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    if crate::top_history::support(s.variant).is_some() {
        return crate::top_history::plan(s, which).await;
    }
    if support(s.variant).is_none() {
        return Err(Error::Unsupported(
            "este motor no guarda los planes de las consultas".into(),
        ));
    }
    let id: i64 = which
        .statement
        .parse()
        .map_err(|_| Error::Query(format!("«{}» no es un queryid", which.statement)))?;
    let x = extension(s).await?.ok_or_else(gone)?;
    let rows = s
        .catalog_text(&format!(
            "SELECT s.query AS query, d.datname::text AS db, current_database()::text AS here
               FROM {}.{} s
               JOIN pg_catalog.pg_database d ON d.oid = s.dbid
              WHERE s.queryid = {id}{}
              LIMIT 1",
            quoted(&x.schema),
            name(s.variant),
            which
                .database
                .as_deref()
                .map(|d| format!(" AND d.datname = {}", lit(s.variant, d)))
                .unwrap_or_default(),
        ))
        .await?;
    let row = rows.first().ok_or_else(gone)?;
    let (db, here) = (cell(row, "db"), cell(row, "here"));
    if db != here {
        return Err(Error::Query(format!(
            "la consulta es de la base «{}»: su plan se pide desde ahí",
            db.unwrap_or_default()
        )));
    }
    let text = cell(row, "query").ok_or_else(gone)?;
    let mut parts = dbine_driver::sql::split_script(&text, &s.dialect()).into_iter();
    let stmt = match (parts.next(), parts.next()) {
        (Some(one), None) if plan::classify(&one.text) != StmtKind::Other => one.text,
        _ => {
            return Err(Error::Unsupported(
                "PostgreSQL no da un plan de este tipo de sentencia".into(),
            ))
        }
    };
    let generic = has_params(&stmt);
    if generic && s.version < 160_000 {
        return Err(Error::Unsupported(
            "pg_stat_statements guarda la consulta sin sus valores, y estimar un plan así necesita PostgreSQL 16 o posterior: abrila en el editor y ponele valores"
                .into(),
        ));
    }
    let options = if generic {
        "GENERIC_PLAN, FORMAT JSON"
    } else {
        "FORMAT JSON"
    };
    check_functions(s, &stmt).await?;
    let explain = format!("EXPLAIN ({options}) {stmt}");
    s.text("BEGIN READ ONLY").await?;
    // The extended protocol takes a single statement.
    let raw = match s.client.prepare(&explain).await {
        Ok(_) => s.text(&explain).await,
        Err(e) => Err(crate::err(e)),
    };
    s.text("ROLLBACK").await?;
    let raw = raw?
        .iter()
        .filter_map(|r| r.get(0))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(StatementPlan {
        plan: plan::pg_json(&stmt, &raw, false).map_err(Error::Query)?,
        compiled_params: vec![],
        estimated_now: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_never_shows_and_a_query_stays_as_it_is() {
        assert_eq!(
            shown("CREATE ROLE ana PASSWORD 'secret'"),
            "CREATE ROLE ana PASSWORD ?"
        );
        let query = "SELECT a\n  FROM t\n WHERE b = $1";
        assert_eq!(shown(query), query);
        // Kept as written when its entry was dropped halfway.
        assert_eq!(
            shown("SELECT a FROM t WHERE b = 'secret'"),
            "SELECT a FROM t WHERE b = ?"
        );
    }

    #[test]
    fn the_names_are_the_catalogs() {
        assert_eq!(
            names_in(
                "SELECT Evil(1), \"Odd \"\"One\" FROM t -- no",
                &crate::script::DIALECT
            ),
            ["1", "Odd \"One", "evil", "from", "select", "t"]
        );
    }

    fn ext(columns: &[&str]) -> Extension {
        Extension {
            schema: "ex\"t".into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            has_info: false,
        }
    }

    #[test]
    fn the_query_uses_the_columns_the_version_has() {
        let opts = TopStatementsOptions {
            database: Some("o'b".into()),
            ..Default::default()
        };
        let new = top_sql(
            Variant::Postgres,
            &ext(&["total_exec_time", "max_exec_time", "shared_blk_read_time"]),
            &opts,
        );
        assert!(new.contains("sum(total_exec_time)") && new.contains("max(max_exec_time)"));
        assert!(new.contains("sum(shared_blk_read_time) AS disk_ms"));
        assert!(new.contains("\"ex\"\"t\".pg_stat_statements"));
        assert!(new.contains("d.datname = E'o''b'"));
        let old = top_sql(
            Variant::Postgres,
            &ext(&["total_time"]),
            &Default::default(),
        );
        assert!(old.contains("sum(total_time)") && old.contains("NULL AS max_ms"));
        assert!(!old.contains("datname ="));
    }

    #[test]
    fn parameters_are_told_from_dollar_quotes() {
        assert!(has_params("SELECT * FROM t WHERE a = $1"));
        assert!(has_params("$2"));
        for no in ["SELECT 1", "SELECT $$x$$", "SELECT a$1 FROM t", "$"] {
            assert!(!has_params(no), "{no}");
        }
    }
}
