//! A user's routine's parameters (the editor's signature help) on the
//! engines whose `pg_proc` is PostgreSQL's: the query and how its rows
//! become one signature per overload. Shared with the Aurora DSQL driver.

use dbine_driver::{ParamMode, RoutineParameter, RoutineSignature};

/// One row per argument of every overload of the routine `$2` in schema
/// `$1` (empty or NULL: the one the session's `search_path` finds), and one
/// row without an ordinal for an overload without arguments: the overload's
/// oid, its kind (`f`, `p`, `a`, `w`), the argument's ordinal, name, type,
/// mode (`i`, `o`, `b`, `v`, `t`), how many inputs have defaults, and the
/// result as `\df` prints it. Every column as text, for both protocols.
///
/// `modern`: `prokind` (PostgreSQL 11+); before it, `proisagg` and
/// `proiswindow`, and no procedures.
pub fn routine_query(modern: bool) -> &'static str {
    if modern {
        MODERN
    } else {
        BEFORE_11
    }
}

macro_rules! routine_query {
    ($kind:literal) => {
        concat!(
            "SELECT p.oid::text, ",
            $kind,
            ", a.ord::text,
        COALESCE(p.proargnames[a.ord], '')::text,
        format_type(a.t, NULL),
        COALESCE(p.proargmodes[a.ord]::text, 'i'),
        p.pronargdefaults::text,
        COALESCE(pg_get_function_result(p.oid), '')
 FROM pg_proc p
 JOIN pg_namespace n ON n.oid = p.pronamespace
 LEFT JOIN LATERAL unnest(COALESCE(p.proallargtypes, p.proargtypes::oid[]))
      WITH ORDINALITY AS a(t, ord) ON true
 WHERE p.proname = $2::text
   AND (n.nspname = $1::text OR (COALESCE($1::text, '') = '' AND pg_function_is_visible(p.oid)))
 ORDER BY p.oid, a.ord"
        )
    };
}

const MODERN: &str = routine_query!("p.prokind::text");
const BEFORE_11: &str =
    routine_query!("CASE WHEN p.proisagg THEN 'a' WHEN p.proiswindow THEN 'w' ELSE 'f' END");

/// H2's parameters of the routine `$2` in schema `$1` (empty: the current
/// one), one row per parameter and one without an ordinal for a routine
/// without them: the specific name (one per overload), the routine type,
/// the ordinal, name, type, mode, default, and the result type.
pub const H2_PARAMETERS: &str = "SELECT r.SPECIFIC_NAME, r.ROUTINE_TYPE, p.ORDINAL_POSITION,
        p.PARAMETER_NAME, p.DATA_TYPE, p.PARAMETER_MODE, p.PARAMETER_DEFAULT, r.DATA_TYPE
 FROM INFORMATION_SCHEMA.ROUTINES r
 LEFT JOIN INFORMATION_SCHEMA.PARAMETERS p
        ON p.SPECIFIC_SCHEMA = r.SPECIFIC_SCHEMA AND p.SPECIFIC_NAME = r.SPECIFIC_NAME
 WHERE r.ROUTINE_SCHEMA = COALESCE(NULLIF($1, ''), CURRENT_SCHEMA) AND r.ROUTINE_NAME = $2
 ORDER BY r.SPECIFIC_NAME, p.ORDINAL_POSITION";

/// A row of [`routine_query`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgParamRow {
    /// The overload's oid.
    pub oid: String,
    /// `f` function, `p` procedure, `a` aggregate, `w` window.
    pub kind: char,
    /// The argument's 1-based ordinal; `None` for an overload without any.
    pub ord: Option<i32>,
    pub name: String,
    pub type_name: String,
    /// `i` in, `o` out, `b` in and out, `v` variadic, `t` a `TABLE` column.
    pub mode: char,
    /// How many of the last input arguments have a default.
    pub nargdefaults: i32,
    /// The result as `pg_get_function_result` prints it.
    pub returns: String,
}

impl PgParamRow {
    /// A row from its eight text cells, in [`routine_query`]'s order.
    pub fn from_cells(c: [Option<&str>; 8]) -> PgParamRow {
        let text = |i: usize| c[i].unwrap_or_default().to_string();
        let letter = |i: usize, or: char| c[i].and_then(|s| s.chars().next()).unwrap_or(or);
        PgParamRow {
            oid: text(0),
            kind: letter(1, 'f'),
            ord: c[2].and_then(|s| s.trim().parse().ok()),
            name: text(3),
            type_name: text(4),
            mode: letter(5, 'i'),
            nargdefaults: c[6].and_then(|s| s.trim().parse().ok()).unwrap_or(0),
            returns: text(7),
        }
    }
}

/// One signature per overload (per oid, in the order they first appear).
/// `TABLE` columns are never parameters; `OUT` ones are a function's result
/// and a procedure's out parameters. The last `nargdefaults` inputs (`IN`,
/// `INOUT`, `VARIADIC`) may be left out. A procedure has no result type.
pub fn pg_signatures(rows: &[PgParamRow]) -> Vec<RoutineSignature> {
    let mut groups: Vec<(&str, Vec<&PgParamRow>)> = Vec::new();
    for r in rows {
        match groups.iter_mut().find(|(oid, _)| *oid == r.oid) {
            Some((_, g)) => g.push(r),
            None => groups.push((&r.oid, vec![r])),
        }
    }
    groups
        .into_iter()
        .map(|(_, mut g)| {
            g.sort_by_key(|r| r.ord);
            let first = g[0];
            let procedure = first.kind == 'p';
            let mut params: Vec<RoutineParameter> = g
                .iter()
                .filter(|r| r.ord.is_some())
                .filter_map(|r| {
                    let mode = match r.mode {
                        'o' if procedure => ParamMode::Out,
                        'o' | 't' => return None,
                        'b' => ParamMode::InOut,
                        'v' => ParamMode::Variadic,
                        _ => ParamMode::In,
                    };
                    Some(RoutineParameter {
                        name: r.name.clone(),
                        data_type: r.type_name.clone(),
                        mode,
                        has_default: false,
                    })
                })
                .collect();
            let defaults = usize::try_from(first.nargdefaults).unwrap_or(0);
            let inputs: Vec<usize> = (0..params.len())
                .filter(|&i| params[i].mode != ParamMode::Out)
                .collect();
            for &i in inputs.iter().rev().take(defaults) {
                params[i].has_default = true;
            }
            RoutineSignature {
                params,
                returns: if procedure {
                    String::new()
                } else {
                    first.returns.clone()
                },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(oid: &str, kind: char, ord: i32, name: &str, ty: &str, mode: char) -> PgParamRow {
        PgParamRow {
            oid: oid.into(),
            kind,
            ord: Some(ord),
            name: name.into(),
            type_name: ty.into(),
            mode,
            nargdefaults: 0,
            returns: if kind == 'p' { "" } else { "integer" }.into(),
        }
    }

    fn names(s: &RoutineSignature) -> Vec<&str> {
        s.params.iter().map(|p| p.name.as_str()).collect()
    }

    fn modes(s: &RoutineSignature) -> Vec<ParamMode> {
        s.params.iter().map(|p| p.mode).collect()
    }

    fn defaults(s: &RoutineSignature) -> Vec<bool> {
        s.params.iter().map(|p| p.has_default).collect()
    }

    #[test]
    fn pg_parameters_mark_the_trailing_defaults() {
        // f(a int, b text default 'x', c int default 1)
        let rows: Vec<PgParamRow> = [
            row("1", 'f', 1, "a", "integer", 'i'),
            row("1", 'f', 2, "b", "text", 'i'),
            row("1", 'f', 3, "c", "integer", 'i'),
        ]
        .into_iter()
        .map(|mut r| {
            r.nargdefaults = 2;
            r
        })
        .collect();
        let s = pg_signatures(&rows);
        assert_eq!(defaults(&s[0]), [false, true, true]);
        assert_eq!(s[0].returns, "integer");
    }

    #[test]
    fn table_and_out_columns_are_not_function_parameters() {
        // f(a int, OUT x int, TABLE y int)
        let rows = [
            row("1", 'f', 1, "a", "integer", 'i'),
            row("1", 'f', 2, "x", "integer", 'o'),
            row("1", 'f', 3, "y", "integer", 't'),
        ];
        assert_eq!(names(&pg_signatures(&rows)[0]), ["a"]);
    }

    #[test]
    fn procedure_out_parameters_stay_out() {
        // p(IN a int, INOUT b int, OUT c int)
        let rows = [
            row("1", 'p', 1, "a", "integer", 'i'),
            row("1", 'p', 2, "b", "integer", 'b'),
            row("1", 'p', 3, "c", "integer", 'o'),
        ];
        let s = pg_signatures(&rows);
        assert_eq!(
            modes(&s[0]),
            [ParamMode::In, ParamMode::InOut, ParamMode::Out]
        );
        assert_eq!(s[0].returns, "");
    }

    #[test]
    fn defaults_skip_out_parameters() {
        // p(a int default 1, OUT c int): the default is a's.
        let mut rows = vec![
            row("1", 'p', 1, "a", "integer", 'i'),
            row("1", 'p', 2, "c", "integer", 'o'),
        ];
        for r in &mut rows {
            r.nargdefaults = 1;
        }
        assert_eq!(defaults(&pg_signatures(&rows)[0]), [true, false]);
    }

    #[test]
    fn overloads_are_separate_signatures() {
        let two_oids = [
            row("1", 'f', 1, "a", "integer", 'i'),
            row("2", 'f', 1, "a", "text", 'i'),
            row("2", 'f', 2, "b", "text", 'v'),
        ];
        let s = pg_signatures(&two_oids);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].params[1].mode, ParamMode::Variadic);
    }

    #[test]
    fn a_routine_without_arguments_has_an_empty_signature() {
        let r = PgParamRow::from_cells([
            Some("7"),
            Some("f"),
            None,
            Some(""),
            None,
            Some("i"),
            Some("0"),
            Some("integer"),
        ]);
        assert_eq!(r.ord, None);
        assert_eq!(
            pg_signatures(&[r]),
            [RoutineSignature {
                params: vec![],
                returns: "integer".into()
            }]
        );
    }

    #[test]
    fn the_query_reads_every_argument_by_ordinal() {
        let q = routine_query(true);
        assert!(q.contains("p.prokind::text") && q.contains("WITH ORDINALITY"));
        assert!(q.contains("COALESCE(p.proallargtypes, p.proargtypes::oid[])"));
        assert!(routine_query(false).contains("p.proisagg"));
        assert!(!routine_query(false).contains("prokind"));
    }
}
