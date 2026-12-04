//! The function catalog (issue #97) of each variant.
//!
//! - PostgreSQL's catalog (most variants, CockroachDB and YugabyteDB too):
//!   `pg_proc` with its comments, so the version, the extensions and the
//!   user's functions count; PostgreSQL's static catalog if that fails
//!   ([`pg_functions`]).
//! - Materialize: `mz_catalog.mz_functions`.
//! - CrateDB: its `pg_proc`, which lists the built-ins, with the type names
//!   from `pg_type`.
//! - Materialize and CrateDB fall back to the SQL standard's functions if
//!   their catalog can't be read.
//! - RisingWave, H2 and Redshift: a static catalog of the built-ins for
//!   the server's version (their `pg_proc` is empty, missing or PostgreSQL
//!   8.0's) plus the user's functions from `rw_catalog.rw_functions`,
//!   `INFORMATION_SCHEMA.ROUTINES` and `pg_proc_info`, with H2's and
//!   Redshift's procedures as `Procedure`, as `pg_proc` gives them.
//! - Denodo: a static catalog of VQL's functions.
//!
//! A routine's parameters ([`routines`]): `pg_proc` wherever the catalog is
//! PostgreSQL's ([`pg_routines`]), `pg_proc_info` on Redshift and
//! `INFORMATION_SCHEMA.PARAMETERS` on H2. Materialize has no user functions,
//! CrateDB's catalog keeps argument types only, and RisingWave's and
//! Denodo's aren't read yet: `Unsupported`.

use crate::catalog::user_schema;
use crate::pg_functions;
use crate::pg_routines::{self, PgParamRow};
use crate::references::trusts_catalog;
use crate::session::{inline, PgSession};
use crate::Variant;
use dbine_driver::functions::{parse_catalog, signatures_from_rows, ParamMode, ParamRow};
use dbine_driver::{Error, FunctionInfo, FunctionKind, ObjectRef, Result, RoutineSignature};
use std::collections::HashMap;
use tokio_postgres::SimpleQueryRow;

const REDSHIFT: &str = include_str!("functions/redshift.txt");
const RISINGWAVE: &str = include_str!("functions/risingwave.txt");
const H2: &str = include_str!("functions/h2.txt");
const DENODO: &str = include_str!("functions/denodo.txt");
/// pgvector's functions, by the extension's version.
const PGVECTOR: &str = include_str!("functions/pgvector.txt");
/// CockroachDB's and CrateDB's vector functions, by the server's release.
const COCKROACH_VECTORS: &str = include_str!("functions/cockroachdb_vectors.txt");
const CRATE_VECTORS: &str = include_str!("functions/cratedb_vectors.txt");

/// Window functions the catalogs that don't say so (Materialize's) list as
/// plain functions.
const WINDOW: &[&str] = &[
    "row_number",
    "rank",
    "dense_rank",
    "percent_rank",
    "cume_dist",
    "ntile",
    "lag",
    "lead",
    "first_value",
    "last_value",
    "nth_value",
];

fn cell(r: &SimpleQueryRow, i: usize) -> &str {
    r.get(i).unwrap_or_default()
}

pub(crate) async fn catalog(s: &PgSession) -> Result<Vec<FunctionInfo>> {
    match s.variant {
        Variant::Materialize => materialize(s).await,
        Variant::CrateDb => cratedb(s).await,
        Variant::RisingWave => {
            // Its PostgreSQL banner carries its own version after `RisingWave-`.
            let version = risingwave_version(s).await;
            Ok(
                with_user_functions(s, RISINGWAVE, version.as_deref(), &[RW_FUNCTIONS], rw_entry)
                    .await,
            )
        }
        Variant::H2 => {
            // Its PostgreSQL banner names PostgreSQL's version, not H2's.
            let version = match s.text("SELECT H2VERSION()").await {
                Ok(rows) => rows.first().map(|r| cell(r, 0).to_string()),
                Err(e) => {
                    tracing::debug!("h2: no version: {e}");
                    None
                }
            };
            Ok(with_user_functions(s, H2, version.as_deref(), &[H2_ROUTINES], h2_entry).await)
        }
        Variant::Redshift => {
            let [info, plain] = redshift_functions(s.variant);
            Ok(with_user_functions(s, REDSHIFT, None, &[&info, &plain], redshift_entry).await)
        }
        Variant::Denodo => Ok(parse_catalog(DENODO, None)),
        _ => Ok(pg(s).await),
    }
}

/// The parameters of `routine`, one signature per overload, by variant
/// (see the module's notes).
pub(crate) async fn routines(s: &PgSession, routine: &ObjectRef) -> Result<Vec<RoutineSignature>> {
    match s.variant {
        Variant::Materialize | Variant::CrateDb | Variant::RisingWave | Variant::Denodo => Err(
            Error::Unsupported("este motor no informa los parámetros de sus rutinas".into()),
        ),
        Variant::H2 => {
            let sql = inline(
                s.variant,
                pg_routines::H2_PARAMETERS,
                &[routine.schema().unwrap_or(""), &routine.name],
            );
            let rows = s.text(&sql).await?;
            Ok(h2_signatures(
                &rows
                    .iter()
                    .map(|r| std::array::from_fn(|i| r.get(i)))
                    .collect::<Vec<_>>(),
            ))
        }
        Variant::Redshift => redshift_routines(s, routine).await,
        _ => {
            let sql = pg_routines::routine_query(pg_functions::modern(s.version));
            // Where the catalog is PostgreSQL's, read with only the server's
            // own functions and operators: the schema the session's path
            // finds is resolved first.
            let rows = if trusts_catalog(s.variant) {
                let schema = s
                    .visible_schema(&routine.kind, routine.schema(), &routine.name)
                    .await?;
                if schema.is_empty() {
                    return Ok(Vec::new());
                }
                s.catalog_text(&inline(s.variant, sql, &[&schema, &routine.name]))
                    .await?
            } else {
                let params = [routine.schema().unwrap_or(""), routine.name.as_str()];
                s.text(&inline(s.variant, sql, &params)).await?
            };
            let rows: Vec<PgParamRow> = rows
                .iter()
                .map(|r| PgParamRow::from_cells(std::array::from_fn(|i| r.get(i))))
                .collect();
            Ok(pg_routines::pg_signatures(&rows))
        }
    }
}

/// H2's [`pg_routines::H2_PARAMETERS`] rows as signatures: one per
/// specific name, the routine's `DATA_TYPE` as the result of a function.
fn h2_signatures(rows: &[[Option<&str>; 8]]) -> Vec<RoutineSignature> {
    let mut out: Vec<ParamRow> = Vec::new();
    for r in rows {
        let overload = r[0].unwrap_or_default();
        if !out.iter().any(|p| p.overload == overload) && r[1] != Some("PROCEDURE") {
            out.push(ParamRow {
                overload,
                position: Some(0),
                name: "",
                data_type: r[7].unwrap_or_default(),
                mode: ParamMode::In,
                has_default: false,
            });
        }
        out.push(ParamRow {
            overload,
            // An ordinal of 0 would read as the result.
            position: r[2].and_then(|p| p.trim().parse().ok()).filter(|p| *p > 0),
            name: r[3].unwrap_or_default(),
            data_type: r[4].unwrap_or_default(),
            mode: ParamMode::from_sql(r[5].unwrap_or_default()),
            has_default: r[6].is_some(),
        });
    }
    signatures_from_rows(out)
}

/// Redshift's routines named `$2` in schema `$1` (empty: the one the path
/// finds): oid, kind, argument names, modes, every argument's type
/// (`proallargtypes`, with the out ones) and the inputs' (`proargtypes`),
/// and the result. From `pg_proc_info`, which tells procedures and out
/// arguments apart; from `pg_proc` (functions with inputs only) if that
/// view can't be read.
fn redshift_routine_queries() -> [String; 2] {
    let query = |from: &str, kind: &str, modes: &str, all_types: &str| {
        format!(
            "SELECT p.oid, {kind}, {modes}, p.proargnames, {all_types}, p.proargtypes,
                    format_type(p.prorettype, NULL)
             FROM {from} p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE p.proname = $2
               AND (n.nspname = $1 OR ($1 = '' AND pg_function_is_visible(p.oid)))
             ORDER BY p.oid"
        )
    };
    [
        query(
            "pg_proc_info",
            "p.prokind",
            "p.proargmodes",
            "p.proallargtypes",
        ),
        query("pg_proc", "'f'", "NULL", "NULL"),
    ]
}

async fn redshift_routines(s: &PgSession, routine: &ObjectRef) -> Result<Vec<RoutineSignature>> {
    let params = [routine.schema().unwrap_or(""), routine.name.as_str()];
    let [info, plain] = redshift_routine_queries();
    let found = match s.text(&inline(s.variant, &info, &params)).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::debug!("redshift: pg_proc_info unavailable: {e}");
            s.text(&inline(s.variant, &plain, &params)).await?
        }
    };
    let routines: Vec<[Option<String>; 7]> = found
        .iter()
        .map(|r| std::array::from_fn(|i| r.get(i).map(str::to_string)))
        .collect();
    let oids: Vec<u32> = routines.iter().flat_map(redshift_type_oids).collect();
    let mut types: HashMap<u32, String> = HashMap::new();
    if !oids.is_empty() {
        let list: Vec<String> = oids.iter().map(u32::to_string).collect();
        let sql = format!(
            "SELECT oid, format_type(oid, NULL) FROM pg_type WHERE oid IN ({})",
            list.join(", ")
        );
        for r in s.text(&sql).await? {
            if let (Some(oid), Some(name)) = (r.get(0).and_then(|o| o.parse().ok()), r.get(1)) {
                types.insert(oid, name.to_string());
            }
        }
    }
    let rows: Vec<PgParamRow> = routines
        .iter()
        .flat_map(|r| redshift_rows(r, &types))
        .collect();
    Ok(pg_routines::pg_signatures(&rows))
}

/// The argument types of a Redshift routine row: `proallargtypes`
/// (`{23,1043}`) when it has out arguments, else `proargtypes` (`23 1043`).
fn redshift_type_oids(r: &[Option<String>; 7]) -> Vec<u32> {
    match r[4].as_deref() {
        Some(all) if !all.is_empty() => pg_array(all)
            .into_iter()
            .filter_map(|o| o?.parse().ok())
            .collect(),
        _ => r[5]
            .as_deref()
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|o| o.parse().ok())
            .collect(),
    }
}

/// A Redshift routine row as [`routine_query`](pg_routines::routine_query)'s
/// rows, one per argument, with the type names from `types`.
fn redshift_rows(r: &[Option<String>; 7], types: &HashMap<u32, String>) -> Vec<PgParamRow> {
    let oid = r[0].clone().unwrap_or_default();
    let kind = r[1]
        .as_deref()
        .and_then(|k| k.chars().next())
        .unwrap_or('f');
    let modes = pg_array(r[2].as_deref().unwrap_or_default());
    let names = pg_array(r[3].as_deref().unwrap_or_default());
    let returns = r[6].clone().unwrap_or_default();
    let row = |ord: Option<i32>, name: String, type_name: String, mode: char| PgParamRow {
        oid: oid.clone(),
        kind,
        ord,
        name,
        type_name,
        mode,
        nargdefaults: 0,
        returns: returns.clone(),
    };
    let oids = redshift_type_oids(r);
    if oids.is_empty() {
        return vec![row(None, String::new(), String::new(), 'i')];
    }
    oids.iter()
        .enumerate()
        .map(|(i, t)| {
            row(
                Some(i as i32 + 1),
                names.get(i).cloned().flatten().unwrap_or_default(),
                types.get(t).cloned().unwrap_or_default(),
                modes
                    .get(i)
                    .cloned()
                    .flatten()
                    .and_then(|m| m.chars().next())
                    .unwrap_or('i'),
            )
        })
        .collect()
}

/// A one-dimensional array as PostgreSQL prints it (`{a,"b c",NULL}`).
fn pg_array(text: &str) -> Vec<Option<String>> {
    let Some(body) = text
        .trim()
        .strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
    else {
        return Vec::new();
    };
    if body.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut chars = body.chars().peekable();
    loop {
        let mut item = String::new();
        let quoted = chars.peek() == Some(&'"');
        if quoted {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => item.extend(chars.next()),
                    '"' => break,
                    c => item.push(c),
                }
            }
        }
        for c in chars.by_ref() {
            if c == ',' {
                break;
            }
            item.push(c);
        }
        out.push(if !quoted && item.eq_ignore_ascii_case("NULL") {
            None
        } else {
            Some(item)
        });
        if chars.peek().is_none() {
            break;
        }
    }
    out
}

/// What a variant whose own catalog can't be read gets: the SQL standard's
/// functions. Not an error: the editor doesn't keep one, so it would run
/// the failing read again and again and never complete a function.
fn standard_fallback(s: &PgSession, what: &str, e: dbine_driver::Error) -> Vec<FunctionInfo> {
    tracing::debug!("{:?}: {what} unavailable: {e}", s.variant);
    parse_catalog(dbine_driver::functions::shared::ANSI, None)
}

/// `pg_proc` (the forms the version may have, in order), or the static
/// catalog for the version when none reads or none lists a function.
async fn pg(s: &PgSession) -> Vec<FunctionInfo> {
    for sql in pg_functions::pg_proc_queries(s.version) {
        match s.text(&sql).await {
            Ok(rows) => {
                let out: Vec<FunctionInfo> = rows
                    .iter()
                    .filter_map(|r| {
                        pg_functions::pg_entry(
                            cell(r, 0),
                            cell(r, 1),
                            cell(r, 2),
                            cell(r, 3),
                            cell(r, 4),
                            cell(r, 5),
                            cell(r, 6) == "t",
                        )
                    })
                    .collect();
                if !out.is_empty() {
                    return out;
                }
                tracing::debug!("{:?}: pg_proc listed no functions", s.variant);
            }
            Err(e) => tracing::debug!("{:?}: pg_proc unavailable: {e}", s.variant),
        }
    }
    let mut out = pg_functions::fallback(s.version);
    out.extend(pgvector_fallback(s).await);
    if s.variant == Variant::Cockroach {
        out.extend(release_catalog(s, "SELECT version()", COCKROACH_VECTORS).await);
    }
    out
}

/// A static catalog for the server's release, read by `sql` (its first
/// cell holds the version: `CockroachDB CCL v26.3.2 (…)`, `6.4.5`); the
/// whole catalog when the release can't be read.
async fn release_catalog(s: &PgSession, sql: &str, catalog: &str) -> Vec<FunctionInfo> {
    let version = match s.text(sql).await {
        Ok(rows) => rows.first().map(|r| cell(r, 0).to_string()),
        Err(e) => {
            tracing::debug!("{:?}: release unknown: {e}", s.variant);
            None
        }
    };
    parse_catalog(catalog, version.as_deref())
}

/// pgvector's functions for its installed version, when `pg_proc` can't
/// say (none if the extension isn't there or the catalog can't be read).
async fn pgvector_fallback(s: &PgSession) -> Vec<FunctionInfo> {
    if !crate::vectors::pgvector(s.variant) {
        return Vec::new();
    }
    match s
        .text("SELECT extversion FROM pg_extension WHERE extname = 'vector'")
        .await
    {
        Ok(rows) => match rows.first().map(|r| cell(r, 0).to_string()) {
            Some(version) => parse_catalog(PGVECTOR, Some(&version)),
            None => Vec::new(),
        },
        Err(e) => {
            tracing::debug!("{:?}: pgvector's version unknown: {e}", s.variant);
            Vec::new()
        }
    }
}

/// A variant's static catalog for its `version` plus the user's functions
/// from the first of `queries` that runs, mapped by `entry`; the static
/// catalog alone if none does.
async fn with_user_functions(
    s: &PgSession,
    builtins: &str,
    version: Option<&str>,
    queries: &[&str],
    entry: fn(&SimpleQueryRow) -> Option<FunctionInfo>,
) -> Vec<FunctionInfo> {
    let mut out = parse_catalog(builtins, version);
    for sql in queries {
        match s.text(sql).await {
            Ok(rows) => {
                out.extend(rows.iter().filter_map(entry));
                break;
            }
            Err(e) => tracing::debug!("{:?}: user functions unavailable: {e}", s.variant),
        }
    }
    out
}

/// RisingWave's version: what follows `RisingWave-` in its `version()`
/// (`PostgreSQL 13.14.0-RisingWave-3.1.0 (…)`).
async fn risingwave_version(s: &PgSession) -> Option<String> {
    match s.text("SELECT version()").await {
        Ok(rows) => rows.first().and_then(|r| risingwave_release(cell(r, 0))),
        Err(e) => {
            tracing::debug!("risingwave: no version: {e}");
            None
        }
    }
}

fn risingwave_release(banner: &str) -> Option<String> {
    let rest = banner.split_once("RisingWave-")?.1;
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_string()).filter(|v| !v.is_empty())
}

/// RisingWave's user-defined functions: schema, name, kind, argument and
/// result types.
const RW_FUNCTIONS: &str = "SELECT n.nspname, f.name, f.type,
        (SELECT string_agg(format_type(u.t, NULL), ', ' ORDER BY u.i)
         FROM unnest(f.arg_type_ids) WITH ORDINALITY AS u(t, i)),
        format_type(f.return_type_id, NULL)
 FROM rw_catalog.rw_functions f JOIN pg_catalog.pg_namespace n ON n.oid = f.schema_id";

fn rw_entry(r: &SimpleQueryRow) -> Option<FunctionInfo> {
    let kind = match cell(r, 2) {
        "AGGREGATE" => FunctionKind::Aggregate,
        "TABLE" => FunctionKind::Table,
        _ => FunctionKind::Scalar,
    };
    user_entry(cell(r, 0), cell(r, 1), kind, cell(r, 3), cell(r, 4), "")
}

/// H2's user routines (`CREATE ALIAS`, `CREATE AGGREGATE`): schema, name,
/// type (`FUNCTION`, `PROCEDURE` for a method without a result,
/// `AGGREGATE`), result, parameters, remarks.
const H2_ROUTINES: &str = "SELECT r.ROUTINE_SCHEMA, r.ROUTINE_NAME, r.ROUTINE_TYPE, r.DATA_TYPE,
        (SELECT LISTAGG(COALESCE(p.PARAMETER_NAME || ' ', '') || p.DATA_TYPE, ', ')
                  WITHIN GROUP (ORDER BY p.ORDINAL_POSITION)
         FROM INFORMATION_SCHEMA.PARAMETERS p
         WHERE p.SPECIFIC_SCHEMA = r.SPECIFIC_SCHEMA AND p.SPECIFIC_NAME = r.SPECIFIC_NAME),
        r.REMARKS
 FROM INFORMATION_SCHEMA.ROUTINES r";

fn h2_entry(r: &SimpleQueryRow) -> Option<FunctionInfo> {
    h2_routine(
        cell(r, 0),
        cell(r, 1),
        cell(r, 2),
        cell(r, 3),
        cell(r, 4),
        cell(r, 5),
    )
}

/// A row of [`H2_ROUTINES`]: procedures are offered after `CALL`.
fn h2_routine(
    schema: &str,
    name: &str,
    routine_type: &str,
    returns: &str,
    args: &str,
    remarks: &str,
) -> Option<FunctionInfo> {
    let kind = match routine_type {
        "AGGREGATE" => FunctionKind::Aggregate,
        "PROCEDURE" => FunctionKind::Procedure,
        _ => FunctionKind::Scalar,
    };
    user_entry(schema, name, kind, args, returns, remarks)
}

/// Redshift's user-defined functions (SQL, Python, Lambda) and stored
/// procedures: from `pg_proc_info`, whose `prokind` tells them apart; from
/// `pg_proc` if that view can't be read, where both read as functions.
fn redshift_functions(v: Variant) -> [String; 2] {
    let query = |from: &str, kind: &str, returns: &str, filter: &str| {
        format!(
            "SELECT n.nspname, p.proname, {kind},
                    oidvectortypes(p.proargtypes), {returns}
             FROM {from} p JOIN pg_namespace n ON n.oid = p.pronamespace
             WHERE {filter}{}",
            user_schema(v, "n.nspname")
        )
    };
    [
        query(
            "pg_proc_info",
            "CASE WHEN p.prokind = 'p' THEN 'p' WHEN p.proretset THEN 't' ELSE 's' END",
            // A procedure has no result, whatever `prorettype` holds.
            "CASE WHEN p.prokind = 'p' THEN '' ELSE format_type(p.prorettype, NULL) END",
            "p.prokind IN ('f', 'p') AND ",
        ),
        query(
            "pg_proc",
            "CASE WHEN p.proretset THEN 't' ELSE 's' END",
            "format_type(p.prorettype, NULL)",
            "",
        ),
    ]
}

fn redshift_entry(r: &SimpleQueryRow) -> Option<FunctionInfo> {
    redshift_routine(cell(r, 0), cell(r, 1), cell(r, 2), cell(r, 3), cell(r, 4))
}

/// A row of [`redshift_functions`]: kind `p` (a stored procedure, offered
/// after `CALL`), `t` (set-returning) or `s`.
fn redshift_routine(
    schema: &str,
    name: &str,
    kind: &str,
    args: &str,
    returns: &str,
) -> Option<FunctionInfo> {
    let kind = match kind {
        "p" => FunctionKind::Procedure,
        "t" => FunctionKind::Table,
        _ => FunctionKind::Scalar,
    };
    user_entry(schema, name, kind, args, returns, "")
}

/// A user's function: always with its schema.
fn user_entry(
    schema: &str,
    name: &str,
    kind: FunctionKind,
    args: &str,
    returns: &str,
    description: &str,
) -> Option<FunctionInfo> {
    if name.is_empty() {
        return None;
    }
    Some(
        FunctionInfo::new(name, kind)
            .args(format!("({args})"))
            .returns(returns)
            .description(description.trim())
            .schema(schema),
    )
}

/// Materialize's functions: schema, name, kind (`a` when `pg_aggregate`
/// has it, `t` for set-returning), argument types, the variadic type, and
/// the result. Its internal and unsafe schemas are left out.
const MZ_FUNCTIONS: &str = "SELECT s.name, f.name,
        CASE WHEN f.oid IN (SELECT a.aggfnoid::oid FROM pg_catalog.pg_aggregate a) THEN 'a'
             WHEN f.returns_set THEN 't' ELSE 's' END,
        (SELECT string_agg(t.name, ', ' ORDER BY x.ord)
         FROM unnest(f.argument_type_ids) WITH ORDINALITY AS x(id, ord)
         JOIN mz_catalog.mz_types t ON t.id = x.id),
        vt.name, rt.name
 FROM mz_catalog.mz_functions f
 JOIN mz_catalog.mz_schemas s ON s.id = f.schema_id
 LEFT JOIN mz_catalog.mz_types rt ON rt.id = f.return_type_id
 LEFT JOIN mz_catalog.mz_types vt ON vt.id = f.variadic_argument_type_id
 WHERE s.name NOT IN ('mz_internal', 'mz_unsafe', 'information_schema')";

async fn materialize(s: &PgSession) -> Result<Vec<FunctionInfo>> {
    let rows = match s.text(MZ_FUNCTIONS).await {
        Ok(rows) => rows,
        Err(e) => return Ok(standard_fallback(s, "mz_functions", e)),
    };
    Ok(rows
        .iter()
        .filter_map(|r| {
            mz_entry(
                cell(r, 0),
                cell(r, 1),
                cell(r, 2),
                cell(r, 3),
                cell(r, 4),
                cell(r, 5),
            )
        })
        .collect())
}

/// A row of [`MZ_FUNCTIONS`]. The variadic argument is the last one.
fn mz_entry(
    schema: &str,
    name: &str,
    kind: &str,
    args: &str,
    variadic: &str,
    returns: &str,
) -> Option<FunctionInfo> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let kind = match kind {
        "a" => FunctionKind::Aggregate,
        "t" => FunctionKind::Table,
        _ if WINDOW.contains(&name) => FunctionKind::Window,
        _ => FunctionKind::Scalar,
    };
    let mut args: Vec<String> = args
        .split(", ")
        .filter(|a| !a.is_empty())
        .map(str::to_string)
        .collect();
    if !variadic.is_empty() {
        match args.last_mut() {
            Some(last) => *last = format!("VARIADIC {last}"),
            None => args.push(format!("VARIADIC {variadic}")),
        }
    }
    let f = FunctionInfo::new(name, kind)
        .args(format!("({})", args.join(", ")))
        .returns(returns);
    Some(if matches!(schema, "pg_catalog" | "mz_catalog") {
        f
    } else {
        f.schema(schema)
    })
}

/// CrateDB's set-returning functions (its `proretset` marks the ones that
/// return arrays instead).
const CRATE_TABLE: &[&str] = &[
    "unnest",
    "generate_series",
    "generate_subscripts",
    "regexp_matches",
    "pg_get_keywords",
    "empty_row",
];

/// CrateDB's own names for operators and syntax (`op_and`, `subscript`,
/// `_cast`…), which `pg_proc` lists next to the functions.
const CRATE_INTERNAL: &[&str] = &[
    "add",
    "and",
    "case",
    "cast",
    "divide",
    "modulus",
    "multiply",
    "or",
    "subscript",
    "subscript_obj",
    "subtract",
    "xor",
];

/// CrateDB's functions: `pg_proc` with the arguments as type oids, which
/// `pg_type` names (CrateDB has no `pg_get_function_arguments`). Without
/// the names the arguments show as `any`.
async fn cratedb(s: &PgSession) -> Result<Vec<FunctionInfo>> {
    let types: HashMap<String, String> = match s
        .text("SELECT oid, format_type(oid, NULL) FROM pg_catalog.pg_type")
        .await
    {
        Ok(rows) => rows
            .iter()
            .map(|r| (cell(r, 0).to_string(), cell(r, 1).to_string()))
            .collect(),
        Err(e) => {
            tracing::debug!("cratedb: type names unavailable: {e}");
            HashMap::new()
        }
    };
    let rows = match s
        .text(
            "SELECT n.nspname, p.proname, p.prokind, p.proargtypes, format_type(p.prorettype, NULL), p.provariadic
             FROM pg_catalog.pg_proc p LEFT JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace",
        )
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            let mut out = standard_fallback(s, "pg_proc", e);
            out.extend(
                release_catalog(
                    s,
                    "SELECT version['number'] FROM sys.nodes LIMIT 1",
                    CRATE_VECTORS,
                )
                .await,
            );
            return Ok(out);
        }
    };
    Ok(rows
        .iter()
        .filter_map(|r| {
            crate_entry(
                cell(r, 0),
                cell(r, 1),
                cell(r, 2),
                cell(r, 3),
                cell(r, 4),
                cell(r, 5),
                &types,
            )
        })
        .collect())
}

/// A row of CrateDB's `pg_proc`: `argtypes` as the server prints its
/// `oidvector` (`23 1043`; `[23, 1043]` in its own console), `variadic` the oid of the
/// variadic argument's type (`0` if none).
fn crate_entry(
    schema: &str,
    name: &str,
    prokind: &str,
    argtypes: &str,
    returns: &str,
    variadic: &str,
    types: &HashMap<String, String>,
) -> Option<FunctionInfo> {
    let ident = name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !ident
        || schema == "information_schema"
        || name.starts_with("op_")
        || name.starts_with("any_")
        || name.ends_with("recv")
        || name.ends_with("send")
        || CRATE_INTERNAL.contains(&name)
    {
        return None;
    }
    let kind = match prokind {
        "a" => FunctionKind::Aggregate,
        "w" => FunctionKind::Window,
        _ if CRATE_TABLE.contains(&name) => FunctionKind::Table,
        _ => FunctionKind::Scalar,
    };
    let type_name = |oid: &str| match types.get(oid) {
        Some(t) if !t.is_empty() && t != "undefined" => t.clone(),
        _ => "any".to_string(),
    };
    let mut args: Vec<String> = argtypes
        .trim_matches(|c| matches!(c, '[' | ']' | '{' | '}'))
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|o| !o.is_empty())
        .map(type_name)
        .collect();
    if !matches!(variadic, "" | "0") {
        if let Some(last) = args.last_mut() {
            *last = format!("VARIADIC {last}");
        }
    }
    // CrateDB names its "any" type `undefined`.
    let returns = returns.replace("undefined", "any");
    let f = FunctionInfo::new(name, kind)
        .args(format!("({})", args.join(", ")))
        .returns(returns);
    // Built-ins have no namespace (or pg_catalog's); a user's function
    // lives in its schema (`doc`).
    Some(if matches!(schema, "" | "pg_catalog") {
        f
    } else {
        f.schema(schema)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(s: &RoutineSignature) -> Vec<(&str, &str, ParamMode, bool)> {
        s.params
            .iter()
            .map(|p| (p.name.as_str(), p.data_type.as_str(), p.mode, p.has_default))
            .collect()
    }

    #[test]
    fn h2_parameters_map_to_signatures() {
        let rows = [
            [
                Some("F_1"),
                Some("FUNCTION"),
                Some("1"),
                Some("A"),
                Some("INTEGER"),
                Some("IN"),
                None,
                Some("INTEGER"),
            ],
            [
                Some("F_1"),
                Some("FUNCTION"),
                Some("2"),
                Some("B"),
                Some("CHARACTER VARYING"),
                Some("IN"),
                Some("'x'"),
                Some("INTEGER"),
            ],
            [
                Some("P_2"),
                Some("PROCEDURE"),
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        ];
        let s = h2_signatures(&rows);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].returns, "INTEGER");
        assert_eq!(
            params(&s[0]),
            [
                ("A", "INTEGER", ParamMode::In, false),
                ("B", "CHARACTER VARYING", ParamMode::In, true)
            ]
        );
        assert_eq!(s[1], RoutineSignature::default());
    }

    #[test]
    fn redshift_rows_read_the_catalog_arrays() {
        assert_eq!(
            pg_array("{a,\"b c\",NULL,\"q\\\"x\"}"),
            [
                Some("a".to_string()),
                Some("b c".to_string()),
                None,
                Some("q\"x".to_string())
            ]
        );
        assert!(pg_array("").is_empty() && pg_array("{}").is_empty());

        let types: HashMap<u32, String> =
            HashMap::from([(23, "integer".into()), (1043, "character varying".into())]);
        let text = |c: [Option<&str>; 7]| c.map(|c| c.map(str::to_string));
        let procedure = text([
            Some("10"),
            Some("p"),
            Some("{i,o}"),
            Some("{a,b}"),
            Some("{23,1043}"),
            Some("23"),
            Some("void"),
        ]);
        assert_eq!(redshift_type_oids(&procedure), [23, 1043]);
        let s = pg_routines::pg_signatures(&redshift_rows(&procedure, &types));
        assert_eq!(
            params(&s[0]),
            [
                ("a", "integer", ParamMode::In, false),
                ("b", "character varying", ParamMode::Out, false)
            ]
        );
        assert_eq!(s[0].returns, "");

        // pg_proc's form: inputs only, as `proargtypes` prints them.
        let function = text([
            Some("11"),
            Some("f"),
            None,
            Some("{x}"),
            None,
            Some("23 1043"),
            Some("integer"),
        ]);
        let s = pg_routines::pg_signatures(&redshift_rows(&function, &types));
        assert_eq!(
            params(&s[0]),
            [
                ("x", "integer", ParamMode::In, false),
                ("", "character varying", ParamMode::In, false)
            ]
        );
        assert_eq!(s[0].returns, "integer");

        let none = text([
            Some("12"),
            Some("f"),
            None,
            None,
            None,
            Some(""),
            Some("integer"),
        ]);
        assert_eq!(
            pg_routines::pg_signatures(&redshift_rows(&none, &types)),
            [RoutineSignature {
                params: vec![],
                returns: "integer".into()
            }]
        );
    }

    #[test]
    fn redshift_reads_routines_from_pg_proc_info_first() {
        let [info, plain] = redshift_routine_queries();
        assert!(info.contains("FROM pg_proc_info p") && info.contains("p.proallargtypes"));
        assert!(plain.contains("FROM pg_proc p") && !plain.contains("prokind"));
    }

    #[test]
    fn the_variant_catalogs_parse_line_by_line() {
        for (engine, text, min) in [
            ("redshift", REDSHIFT, 200),
            ("risingwave", RISINGWAVE, 200),
            ("h2", H2, 200),
            ("denodo", DENODO, 100),
            ("pgvector", PGVECTOR, 35),
        ] {
            let mut entries = 0;
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                assert_eq!(
                    parse_catalog(line, None).len(),
                    1,
                    "{engine}: unreadable: {line}"
                );
                entries += 1;
            }
            assert!(entries >= min, "{engine}: {entries}");
        }
    }

    #[test]
    fn pgvector_functions_follow_the_extension_version() {
        let names = |v: &str| -> Vec<String> {
            parse_catalog(PGVECTOR, Some(v))
                .into_iter()
                .map(|f| f.name)
                .collect()
        };
        let old = names("0.4.1");
        assert!(old.contains(&"cosine_distance".to_string()));
        assert!(!old.contains(&"l1_distance".to_string()));
        assert!(!old.contains(&"binary_quantize".to_string()));
        let new = names("0.8.0");
        assert!(new.contains(&"binary_quantize".to_string()));
        assert!(new.contains(&"<=>".to_string()));
    }

    /// CockroachDB's and CrateDB's vector functions, for when their
    /// function catalog can't be read, by the release that added them;
    /// RisingWave's checked per function.
    #[test]
    fn sibling_vector_functions_follow_the_release() {
        let names = |catalog: &str, v: &str| -> Vec<String> {
            parse_catalog(catalog, Some(v))
                .into_iter()
                .map(|f| f.name)
                .collect()
        };
        let crdb = names(
            COCKROACH_VECTORS,
            "CockroachDB CCL v26.3.2 (aarch64-unknown-linux-gnu)",
        );
        for f in [
            "cosine_distance",
            "inner_product",
            "l1_distance",
            "l2_distance",
            "vector_dims",
            "vector_norm",
            "<->",
            "<#>",
            "<=>",
        ] {
            assert!(crdb.contains(&f.to_string()), "{f}");
        }
        assert!(names(COCKROACH_VECTORS, "CockroachDB CCL v24.1.0").is_empty());
        let cr = names(CRATE_VECTORS, "6.4.5");
        assert_eq!(cr, ["knn_match", "vector_similarity"]);
        assert_eq!(names(CRATE_VECTORS, "5.7.2"), ["knn_match"]);
        assert!(names(CRATE_VECTORS, "5.4.0").is_empty());
        let rw = |v| names(RISINGWAVE, v);
        assert!(!rw("2.5.3").contains(&"l2_distance".to_string()));
        assert!(rw("2.6.0").contains(&"l2_normalize".to_string()));
        assert!(!rw("2.6.3").contains(&"subvector".to_string()));
        assert!(rw("2.7.0").contains(&"subvector".to_string()));
    }

    #[test]
    fn materialize_rows_map_to_entries() {
        let f = mz_entry("pg_catalog", "string_agg", "a", "text, text", "", "text").unwrap();
        assert_eq!(
            (
                f.kind,
                f.args.as_str(),
                f.returns.as_str(),
                f.schema.as_str()
            ),
            (FunctionKind::Aggregate, "(text, text)", "text", "")
        );
        let concat = mz_entry("pg_catalog", "concat", "s", "any", "any", "text").unwrap();
        assert_eq!(concat.args, "(VARIADIC any)");
        assert_eq!(
            mz_entry("pg_catalog", "lag", "s", "anyelement", "", "anyelement")
                .unwrap()
                .kind,
            FunctionKind::Window
        );
        let series = mz_entry("mz_catalog", "unnest", "t", "list", "", "any").unwrap();
        assert_eq!(
            (series.kind, series.schema.as_str()),
            (FunctionKind::Table, "")
        );
        assert_eq!(
            mz_entry("mz_catalog", "mz_now", "s", "", "", "mz_timestamp")
                .unwrap()
                .args,
            "()"
        );
        assert!(mz_entry("pg_catalog", "+", "s", "", "", "").is_none());
    }

    #[test]
    fn cratedb_rows_map_to_entries() {
        let types: HashMap<String, String> = [
            ("23", "integer"),
            ("1043", "text"),
            ("1184", "timestamp with time zone"),
            ("2276", "undefined"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let f = crate_entry(
            "",
            "date_trunc",
            "f",
            "[1043, 1043, 1184]",
            "timestamp with time zone",
            "0",
            &types,
        )
        .unwrap();
        assert_eq!(f.kind, FunctionKind::Scalar);
        assert_eq!(f.args, "(text, text, timestamp with time zone)");
        assert_eq!(f.schema, "");
        let concat = crate_entry("", "concat", "f", "1043", "text", "1043", &types).unwrap();
        let two = crate_entry("", "concat", "f", "1043 23", "text", "0", &types).unwrap();
        assert_eq!(two.args, "(text, integer)");
        assert_eq!(concat.args, "(VARIADIC text)");
        let count = crate_entry("", "count", "a", "[2276]", "bigint", "0", &types).unwrap();
        assert_eq!(
            (count.kind, count.args.as_str()),
            (FunctionKind::Aggregate, "(any)")
        );
        assert_eq!(
            crate_entry("", "row_number", "w", "[]", "integer", "0", &types)
                .unwrap()
                .kind,
            FunctionKind::Window
        );
        assert_eq!(
            crate_entry(
                "",
                "generate_series",
                "f",
                "[23, 23]",
                "integer",
                "0",
                &types
            )
            .unwrap()
            .kind,
            FunctionKind::Table
        );
        let array =
            crate_entry("", "array_agg", "a", "[2276]", "undefined[]", "0", &types).unwrap();
        assert_eq!(array.returns, "any[]");
        let mine = crate_entry("doc", "my_fn", "f", "[23]", "integer", "0", &types).unwrap();
        assert_eq!(mine.schema, "doc");
        for name in [
            "op_and",
            "any_=",
            "_cast",
            "int4recv",
            "textsend",
            "subscript",
            "extract_YEAR",
            "add",
        ] {
            assert!(
                crate_entry("", name, "f", "[]", "integer", "0", &types).is_none(),
                "{name}"
            );
        }
        assert!(crate_entry(
            "information_schema",
            "_pg_expandarray",
            "f",
            "[]",
            "",
            "0",
            &types
        )
        .is_none());
    }

    #[test]
    fn risingwave_reports_its_version_in_the_banner() {
        assert_eq!(
            risingwave_release(
                "PostgreSQL 13.14.0-RisingWave-2.6.1 (4c1a4bc6f2d33cab1b4bc2ad5a1b0bd5a3e8b4a1)"
            )
            .as_deref(),
            Some("2.6.1")
        );
        assert_eq!(
            risingwave_release("PostgreSQL 13.14.0-RisingWave-1.10.0-alpha (x)").as_deref(),
            Some("1.10.0")
        );
        assert_eq!(risingwave_release("PostgreSQL 16.2"), None);
        // The static catalog follows it.
        let names = |v| {
            parse_catalog(RISINGWAVE, v)
                .into_iter()
                .map(|f| f.name)
                .collect::<Vec<_>>()
        };
        assert!(names(Some("1.9.0")).iter().all(|n| n != "map_keys"));
        assert!(names(Some("2.6.1")).iter().any(|n| n == "map_keys"));
        assert!(names(Some("1.9.0")).iter().any(|n| n == "tumble"));
    }

    #[test]
    fn redshift_lists_its_procedures_as_procedure() {
        let [info, plain] = redshift_functions(Variant::Redshift);
        assert!(info.contains("FROM pg_proc_info p") && info.contains("p.prokind IN ('f', 'p')"));
        assert!(info.contains("WHEN p.prokind = 'p' THEN 'p'"));
        assert!(!info.contains("p.prokind = 'f' AND"));
        // `pg_proc` alone can't tell them apart: everything stays a function.
        assert!(plain.contains("FROM pg_proc p") && !plain.contains("prokind"));
        let p = redshift_routine("public", "cerrar_mes", "p", "date, integer", "").unwrap();
        assert_eq!(
            (
                p.kind,
                p.schema.as_str(),
                p.args.as_str(),
                p.returns.as_str()
            ),
            (FunctionKind::Procedure, "public", "(date, integer)", "")
        );
        let t = redshift_routine("public", "serie", "t", "integer", "integer").unwrap();
        assert_eq!(t.kind, FunctionKind::Table);
        let f = redshift_routine("public", "f", "s", "", "integer").unwrap();
        assert_eq!((f.kind, f.args.as_str()), (FunctionKind::Scalar, "()"));
    }

    #[test]
    fn h2_lists_its_procedures_as_procedure() {
        assert!(!H2_ROUTINES.contains("'PROCEDURE'"));
        let p = h2_routine("PUBLIC", "CERRAR_MES", "PROCEDURE", "", "P1 DATE", "").unwrap();
        assert_eq!(
            (
                p.kind,
                p.schema.as_str(),
                p.args.as_str(),
                p.returns.as_str()
            ),
            (FunctionKind::Procedure, "PUBLIC", "(P1 DATE)", "")
        );
        let a = h2_routine("PUBLIC", "MEDIANA", "AGGREGATE", "DOUBLE PRECISION", "", "").unwrap();
        assert_eq!(a.kind, FunctionKind::Aggregate);
        let f = h2_routine("PUBLIC", "F", "FUNCTION", "INTEGER", "P1 INTEGER", " suma ").unwrap();
        assert_eq!(
            (f.kind, f.returns.as_str(), f.description.as_str()),
            (FunctionKind::Scalar, "INTEGER", "suma")
        );
    }

    #[test]
    fn user_entries_carry_their_schema() {
        let f = user_entry(
            "public",
            "add_one",
            FunctionKind::Scalar,
            "integer",
            "integer",
            " adds ",
        )
        .unwrap();
        assert_eq!(
            (f.args.as_str(), f.schema.as_str(), f.description.as_str()),
            ("(integer)", "public", "adds")
        );
    }
}
