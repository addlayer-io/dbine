//! The function catalog for the editor's completion (#97). Spanner doesn't
//! list its built-ins, so they come from a static catalog of Google's
//! GoogleSQL documentation for Spanner; the database's own functions (the
//! change stream read functions, `READ_<stream>`) come from
//! `INFORMATION_SCHEMA.ROUTINES` with their `PARAMETERS`, in one query.
//! The emulator has no `ROUTINES`: there they come from
//! `INFORMATION_SCHEMA.CHANGE_STREAMS`, with the documented signature.
//!
//! A routine's parameters come from the same `ROUTINES` and `PARAMETERS`,
//! in the routine's own schema. Where those views don't exist (the
//! emulator) the answer is `Unsupported` (no parameters, for good) and the
//! editor keeps the catalog's documented signature; any other failure is
//! an error, which the editor asks again later.

use crate::SpannerSession;
use dbine_driver::functions::{
    parse_catalog, signatures_from_rows, FunctionInfo, FunctionKind, ParamMode, ParamRow,
    RoutineSignature,
};
use dbine_driver::{Error, ObjectRef, Result};

/// Spanner's GoogleSQL built-ins, from Google's documentation (the "All
/// functions" list and each function's syntax).
const SPANNER: &str = include_str!("functions/spanner.txt");

/// The routines: name, result, `name type` parameters and schema (empty:
/// the default one).
const ROUTINES_SQL: &str = "SELECT r.ROUTINE_NAME, r.DATA_TYPE, \
     ARRAY_TO_STRING(ARRAY(SELECT CONCAT(p.PARAMETER_NAME, ' ', p.DATA_TYPE) \
       FROM INFORMATION_SCHEMA.PARAMETERS AS p \
       WHERE p.SPECIFIC_SCHEMA = r.SPECIFIC_SCHEMA AND p.SPECIFIC_NAME = r.SPECIFIC_NAME \
       ORDER BY p.ORDINAL_POSITION), ', '), \
     r.ROUTINE_SCHEMA \
     FROM INFORMATION_SCHEMA.ROUTINES AS r";

/// One routine's parameters (`@p0` its name, `@p1` its schema: empty for
/// the default one; [`routine_args`]): the specific name, each
/// parameter's ordinal, name, type and default, and the routine's type.
const PARAMETERS_SQL: &str = "SELECT r.SPECIFIC_NAME, p.ORDINAL_POSITION, p.PARAMETER_NAME, \
     p.DATA_TYPE, p.PARAMETER_DEFAULT, r.DATA_TYPE \
     FROM INFORMATION_SCHEMA.ROUTINES AS r \
     LEFT JOIN INFORMATION_SCHEMA.PARAMETERS AS p \
       ON p.SPECIFIC_SCHEMA = r.SPECIFIC_SCHEMA AND p.SPECIFIC_NAME = r.SPECIFIC_NAME \
     WHERE r.ROUTINE_SCHEMA = @p1 AND r.ROUTINE_NAME = @p0 \
     ORDER BY r.SPECIFIC_NAME, p.ORDINAL_POSITION";

/// [`PARAMETERS_SQL`]'s arguments for `routine`, as its catalog entry
/// names it: the name, and the schema ('' for the default one).
fn routine_args(routine: &ObjectRef) -> [&str; 2] {
    [routine.name.as_str(), routine.schema().unwrap_or("")]
}

/// Whether a read failed because `INFORMATION_SCHEMA.ROUTINES` or
/// `PARAMETERS` doesn't exist, as the error says it.
fn views_missing(message: &str) -> bool {
    let view = message.contains("INFORMATION_SCHEMA.ROUTINES")
        || message.contains("INFORMATION_SCHEMA.PARAMETERS");
    view && (message.contains("not found") || message.contains("NOT_FOUND"))
}

/// How many of `ROUTINES` and `PARAMETERS` the database has, asked when the
/// read fails without saying why (the emulator's gateway answers "failed
/// to marshal error message").
const ROUTINE_VIEWS_SQL: &str = "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES \
     WHERE TABLE_SCHEMA = 'INFORMATION_SCHEMA' AND TABLE_NAME IN ('ROUTINES', 'PARAMETERS')";

const CHANGE_STREAMS_SQL: &str = "SELECT CHANGE_STREAM_NAME FROM INFORMATION_SCHEMA.CHANGE_STREAMS";

/// The arguments of a change stream's read function, as Spanner documents
/// them for GoogleSQL.
const READ_ARGS: &str = "(start_timestamp TIMESTAMP, end_timestamp TIMESTAMP, \
     partition_token STRING, heartbeat_milliseconds INT64[, read_options ARRAY<STRING>])";

impl SpannerSession {
    pub(crate) async fn function_list(&mut self) -> Result<Vec<FunctionInfo>> {
        let mut list = built_ins();
        match self.text_rows(ROUTINES_SQL, &[]).await {
            Ok(rows) => list.extend(rows.iter().filter_map(|r| from_routine(r))),
            Err(e) => {
                tracing::debug!("spanner: INFORMATION_SCHEMA.ROUTINES unreadable: {e}");
                match self.text_rows(CHANGE_STREAMS_SQL, &[]).await {
                    Ok(rows) => list.extend(rows.iter().filter_map(|r| read_function(r))),
                    Err(e) => tracing::debug!("spanner: change streams unreadable: {e}"),
                }
            }
        }
        Ok(list)
    }

    /// The parameters of `routine` (a change stream's read function), in
    /// its schema; `Unsupported` where the views don't exist (see the
    /// module's notes), an error otherwise.
    pub(crate) async fn routine_parameters_impl(
        &mut self,
        routine: &ObjectRef,
    ) -> Result<Vec<RoutineSignature>> {
        let e = match self.text_rows(PARAMETERS_SQL, &routine_args(routine)).await {
            Ok(rows) => return Ok(parameters_from_rows(&rows)),
            Err(e) => e,
        };
        let missing = views_missing(&e.to_string())
            || match self.text_rows(ROUTINE_VIEWS_SQL, &[]).await {
                Ok(rows) => {
                    rows.first()
                        .and_then(|r| r.first().cloned().flatten())
                        .as_deref()
                        != Some("2")
                }
                Err(_) => false,
            };
        if missing {
            tracing::debug!("spanner: routine views missing: {e}");
            return Err(Error::Unsupported(
                "este motor no informa los parámetros de sus rutinas".into(),
            ));
        }
        Err(e)
    }
}

/// [`PARAMETERS_SQL`]'s rows as one signature per routine: parameters by
/// ordinal, a default makes one optional, the routine's type is the result.
pub(crate) fn parameters_from_rows(rows: &[Vec<Option<String>>]) -> Vec<RoutineSignature> {
    let texts: Vec<[String; 5]> = rows
        .iter()
        .map(|r| [0, 2, 3, 5, 1].map(|i| r.get(i).cloned().flatten().unwrap_or_default()))
        .collect();
    let mut out: Vec<ParamRow> = Vec::new();
    for (r, t) in rows.iter().zip(&texts) {
        if !out.iter().any(|p| p.overload == t[0]) {
            out.push(ParamRow {
                overload: &t[0],
                position: Some(0),
                name: "",
                data_type: &t[3],
                mode: ParamMode::In,
                has_default: false,
            });
        }
        out.push(ParamRow {
            overload: &t[0],
            position: t[4].parse().ok().filter(|p| *p > 0),
            name: &t[1],
            data_type: &t[2],
            mode: ParamMode::In,
            has_default: r.get(4).cloned().flatten().is_some(),
        });
    }
    signatures_from_rows(out)
}

/// `READ_<stream>` for a row of `INFORMATION_SCHEMA.CHANGE_STREAMS`.
pub(crate) fn read_function(r: &[Option<String>]) -> Option<FunctionInfo> {
    let stream = r.first().cloned().flatten().filter(|s| !s.is_empty())?;
    Some(FunctionInfo::new(format!("READ_{stream}"), FunctionKind::Table).args(READ_ARGS))
}

/// The static catalog, with namespaced names (`NET.HOST`, `ML.PREDICT`)
/// split into their namespace and name.
pub(crate) fn built_ins() -> Vec<FunctionInfo> {
    parse_catalog(SPANNER, None)
        .into_iter()
        .map(split_namespace)
        .collect()
}

fn split_namespace(f: FunctionInfo) -> FunctionInfo {
    match f.name.rsplit_once('.') {
        Some((ns, name)) => {
            let (ns, name) = (ns.to_string(), name.to_string());
            FunctionInfo { name, ..f }.schema(ns)
        }
        None => f,
    }
}

/// A row of the routines query: a change stream read function, used where
/// a table goes.
pub(crate) fn from_routine(r: &[Option<String>]) -> Option<FunctionInfo> {
    let cell = |i: usize| r.get(i).cloned().flatten().unwrap_or_default();
    let name = cell(0);
    if name.is_empty() {
        return None;
    }
    Some(
        FunctionInfo::new(name, FunctionKind::Table)
            .args(format!("({})", cell(2)))
            .returns(cell(1))
            .schema(cell(3)),
    )
}

/// The guard against documentation examples, shared with BigQuery's
/// catalog, which comes from the same GoogleSQL pages.
#[cfg(test)]
#[path = "../../bigquery/src/functions/examples.rs"]
mod examples;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_static_catalog_parses() {
        let mut n = 0;
        for line in SPANNER.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            n += 1;
            let parsed = parse_catalog(line, None);
            assert_eq!(parsed.len(), 1, "unreadable: {line}");
            assert!(
                !examples::is_example(&parsed[0].args),
                "an example, not a syntax form: {line}"
            );
        }
        assert!(n > 200, "{n}");
        let list = built_ins();
        let find = |name: &str| list.iter().find(|f| f.name == name);
        // Bare names only: `AI.IF` isn't `IF`.
        let kinds = |name: &str| {
            list.iter()
                .filter(|f| f.name == name && f.schema.is_empty())
                .map(|f| f.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(find("COUNT").unwrap().kind, FunctionKind::Aggregate);
        assert_eq!(kinds("COUNT").len(), 2);
        assert_eq!(kinds("SEARCH").len(), 1);
        assert_eq!(kinds("FORMAT").len(), 1);
        assert_eq!(find("ABS").unwrap().args, "(X)");
        assert!(find("PENDING_COMMIT_TIMESTAMP").is_some());
        let host = find("HOST").unwrap();
        assert_eq!(host.schema, "NET");
        assert!(list.iter().all(|f| !f.name.contains('.')));
        // BigQuery's, not Spanner's.
        assert!(find("APPENDS").is_none());
        for name in [
            "ADDDATE",
            "SUBDATE",
            "LCASE",
            "UCASE",
            "FLOAT32",
            "FLOAT32_ARRAY",
            "FLOAT64",
            "FLOAT64_ARRAY",
            "LAX_FLOAT64",
            "COALESCE",
            "IF",
            "IFNULL",
            "NULLIF",
            "ELEMENT_ID",
            "LABELS",
            "PATH_LENGTH",
        ] {
            assert_eq!(kinds(name), [FunctionKind::Scalar], "{name}");
        }
        assert_eq!(kinds("IS_FIRST"), [FunctionKind::Window]);
    }

    #[test]
    fn routine_rows_map_into_entries() {
        let f = from_routine(&[
            Some("READ_SingersStream".into()),
            Some("ARRAY<STRUCT<…>>".into()),
            Some("start_timestamp TIMESTAMP, end_timestamp TIMESTAMP, partition_token STRING, heartbeat_milliseconds INT64, read_options ARRAY<STRING>".into()),
        ])
        .unwrap();
        assert_eq!(f.kind, FunctionKind::Table);
        assert!(f.args.starts_with("(start_timestamp TIMESTAMP"));
        assert!(f.schema.is_empty());
        assert!(from_routine(&[None, None, None]).is_none());

        let f = read_function(&[Some("SingersStream".into())]).unwrap();
        assert_eq!(f.name, "READ_SingersStream");
        assert_eq!(f.kind, FunctionKind::Table);
        assert!(f
            .args
            .starts_with("(start_timestamp TIMESTAMP, end_timestamp"));
        assert!(read_function(&[None]).is_none());
    }

    #[test]
    fn spanner_parameters_map() {
        let row = |cells: [Option<&str>; 6]| cells.map(|c| c.map(str::to_string)).to_vec();
        let rows = vec![
            row([
                Some("READ_s"),
                Some("1"),
                Some("start_timestamp"),
                Some("TIMESTAMP"),
                None,
                Some("ARRAY<STRUCT<x STRING>>"),
            ]),
            row([
                Some("READ_s"),
                Some("5"),
                Some("read_options"),
                Some("ARRAY<STRING>"),
                Some("NULL"),
                Some("ARRAY<STRUCT<x STRING>>"),
            ]),
        ];
        let s = parameters_from_rows(&rows);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].returns, "ARRAY<STRUCT<x STRING>>");
        assert_eq!(
            s[0].params
                .iter()
                .map(|p| (p.name.as_str(), p.has_default))
                .collect::<Vec<_>>(),
            [("start_timestamp", false), ("read_options", true)]
        );
        assert!(PARAMETERS_SQL.contains("ROUTINE_NAME = @p0"));
    }

    #[test]
    fn a_routine_is_read_in_its_own_schema() {
        let routine = |schema: Option<&str>| ObjectRef {
            kind: "function".into(),
            schema: schema.map(str::to_string),
            name: "READ_s".into(),
        };
        assert_eq!(
            routine_args(&routine(Some("analytics"))),
            ["READ_s", "analytics"]
        );
        // The default schema is the empty one.
        assert_eq!(routine_args(&routine(None)), ["READ_s", ""]);
        assert!(
            PARAMETERS_SQL.contains("r.ROUTINE_SCHEMA = @p1"),
            "{PARAMETERS_SQL}"
        );
        assert!(PARAMETERS_SQL.contains("p.SPECIFIC_SCHEMA = r.SPECIFIC_SCHEMA"));
        // The catalog names a named schema's read function with it.
        let f = from_routine(&[
            Some("READ_s".into()),
            Some("ARRAY<STRUCT<x STRING>>".into()),
            Some("start_timestamp TIMESTAMP".into()),
            Some("analytics".into()),
        ])
        .unwrap();
        assert_eq!(f.schema, "analytics");
    }

    #[test]
    fn only_missing_views_read_as_no_parameters() {
        // The emulator has no ROUTINES or PARAMETERS: nothing to read, ever.
        assert!(views_missing(
            "Table not found: INFORMATION_SCHEMA.PARAMETERS"
        ));
        assert!(views_missing(
            "NOT_FOUND: Table not found: INFORMATION_SCHEMA.ROUTINES [at 1:6]"
        ));
        // Anything else is a failure, asked again later.
        assert!(!views_missing(
            "DEADLINE_EXCEEDED: Deadline expired before operation could complete."
        ));
        assert!(!views_missing("Table not found: Singers"));
    }
}
