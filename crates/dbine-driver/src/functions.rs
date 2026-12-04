//! The functions an engine's query language offers, for the editor's
//! completion (issue #97): SQL functions, and what plays their part in other
//! languages (Redis commands, MongoDB operators, Cypher and Flux functions…).
//!
//! A driver reads them from the server where the server lists them, so its
//! version, extensions and the user's own functions count. Otherwise it
//! returns the built-ins its engine documents, from a static catalog
//! ([`parse_catalog`]) filtered by the server's version. Static catalogs carry
//! no descriptions: a description is shown only when the server gives one,
//! as the server writes it.

use serde::{Deserialize, Serialize};

/// What a catalog entry is, which decides where the editor offers it and
/// what selecting it inserts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionKind {
    /// A function called with parentheses: `upper(x)`.
    Scalar,
    /// An aggregate: `count(*)`, `approx_distinct(x)`.
    Aggregate,
    /// A window function: `row_number() OVER (…)`.
    Window,
    /// A table function, used where a table goes: `generate_series(1, 10)`.
    Table,
    /// An operator written as a name, without parentheses: MongoDB's `$match`,
    /// CouchDB's `$regex`.
    Operator,
    /// A command at the start of a line: Redis `HSET`, etcd `get`.
    Command,
    /// A stored procedure, run by `CALL p(…)` or `EXEC p …` rather than
    /// inside an expression. In a [`FunctionInfo`] it travels as `command`
    /// plus `procedure: true`, so an app older than this kind still reads
    /// the catalog (and leaves the entry out of its SQL editor).
    Procedure,
    /// A kind from a driver newer than this app: read, never offered.
    #[serde(other)]
    Unknown,
}

impl FunctionKind {
    /// The one-letter code of the static catalogs.
    pub fn from_code(code: &str) -> Option<FunctionKind> {
        Some(match code {
            "s" => FunctionKind::Scalar,
            "a" => FunctionKind::Aggregate,
            "w" => FunctionKind::Window,
            "t" => FunctionKind::Table,
            "o" => FunctionKind::Operator,
            "c" => FunctionKind::Command,
            "p" => FunctionKind::Procedure,
            _ => return None,
        })
    }
}

/// How a routine's parameter passes its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamMode {
    /// The caller passes a value in.
    #[default]
    In,
    /// The routine passes a value out.
    Out,
    /// Both: T-SQL `OUTPUT`, `INOUT`, `IN OUT`.
    InOut,
    /// Any number of trailing values: PostgreSQL `VARIADIC`.
    Variadic,
}

impl ParamMode {
    /// The mode from the word an engine's catalog writes: `IN` or nothing →
    /// `In`, `OUT`, `INOUT` / `IN OUT` / `IN/OUT` → `InOut`, `VARIADIC`. Case
    /// and surrounding spaces don't count; an unknown word reads as `In`.
    pub fn from_sql(text: &str) -> ParamMode {
        let word: String = text
            .chars()
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        match word.as_str() {
            "OUT" => ParamMode::Out,
            "INOUT" => ParamMode::InOut,
            "VARIADIC" => ParamMode::Variadic,
            _ => ParamMode::In,
        }
    }
}

/// One parameter of a routine, as the engine's catalog gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineParameter {
    /// As the engine writes it: `p_mes`, `@mes`. Empty for an unnamed one.
    pub name: String,
    /// The type as the engine writes it: `integer`, `nvarchar(10)`. Empty
    /// when the catalog doesn't say.
    #[serde(default)]
    pub data_type: String,
    #[serde(default)]
    pub mode: ParamMode,
    /// Whether the caller may leave it out (the routine declares a default).
    #[serde(default)]
    pub has_default: bool,
}

/// One overload of a routine: its parameters in order and its result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutineSignature {
    #[serde(default)]
    pub params: Vec<RoutineParameter>,
    /// The result type as the engine writes it. Empty for a procedure, or
    /// when the catalog doesn't say.
    #[serde(default)]
    pub returns: String,
}

/// One row of a catalog that lists a routine's parameters one per row, for
/// [`signatures_from_rows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamRow<'a> {
    /// What tells one overload from another: a specific name, an object
    /// id, a subprogram number.
    pub overload: &'a str,
    /// The parameter's ordinal: `0` is the result, `None` a routine with no
    /// parameters (the row of an outer join that found none).
    pub position: Option<i32>,
    pub name: &'a str,
    pub data_type: &'a str,
    pub mode: ParamMode,
    pub has_default: bool,
}

/// Groups parameter rows into one signature per overload, in the order the
/// overloads first appear. In each, position 0 gives the result type, the
/// others are the parameters sorted by position, and a row without a
/// position adds nothing (an overload with no parameters).
pub fn signatures_from_rows<'a>(
    rows: impl IntoIterator<Item = ParamRow<'a>>,
) -> Vec<RoutineSignature> {
    let mut order: std::collections::HashMap<&'a str, usize> = std::collections::HashMap::new();
    let mut groups: Vec<(Vec<(i32, RoutineParameter)>, String)> = Vec::new();
    for row in rows {
        let at = *order.entry(row.overload).or_insert_with(|| {
            groups.push((Vec::new(), String::new()));
            groups.len() - 1
        });
        let (params, returns) = &mut groups[at];
        match row.position {
            None => {}
            Some(0) => *returns = row.data_type.to_string(),
            Some(position) => params.push((
                position,
                RoutineParameter {
                    name: row.name.to_string(),
                    data_type: row.data_type.to_string(),
                    mode: row.mode,
                    has_default: row.has_default,
                },
            )),
        }
    }
    groups
        .into_iter()
        .map(|(mut params, returns)| {
            params.sort_by_key(|(position, _)| *position);
            RoutineSignature {
                params: params.into_iter().map(|(_, p)| p).collect(),
                returns,
            }
        })
        .collect()
}

/// One entry of the catalog. Overloads are separate entries with the same
/// name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FunctionInfoWire", into = "FunctionInfoWire")]
pub struct FunctionInfo {
    pub name: String,
    pub kind: FunctionKind,
    /// The arguments as the engine documents them, with their parentheses:
    /// `(x, accuracy)`, `(key field value [field value ...])` for a command.
    /// Empty when there is nothing to show.
    #[serde(default)]
    pub args: String,
    /// The result type, when known: `bigint`, `double`.
    #[serde(default)]
    pub returns: String,
    /// What the server says about it, as the server writes it. Empty for
    /// static catalogs.
    #[serde(default)]
    pub description: String,
    /// The schema, package or namespace it lives in when it isn't a
    /// built-in reached by its bare name (a user's function in `sales`,
    /// Flux's `strings`). Empty otherwise.
    #[serde(default)]
    pub schema: String,
    /// The editor language the entry belongs to when it isn't the driver's
    /// own: `sql` for the SQL lines of a JSON console (Elasticsearch,
    /// OpenSearch and Solr run `SELECT`/`SHOW` lines next to their JSON
    /// requests). Empty for the driver's language.
    #[serde(default)]
    pub language: String,
}

/// [`FunctionInfo`] as it travels (plugin protocol, Bastion, the app's
/// web side). A procedure goes as kind `command` with `procedure: true`:
/// an app older than [`FunctionKind::Procedure`] fails to read an unknown
/// kind, and a decode error drops the whole channel; `command` it reads,
/// and its SQL editors never offer one. Other entries carry no flag.
#[derive(Serialize, Deserialize)]
struct FunctionInfoWire {
    name: String,
    kind: FunctionKind,
    #[serde(default)]
    args: String,
    #[serde(default)]
    returns: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    schema: String,
    #[serde(default)]
    language: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    procedure: bool,
}

impl From<FunctionInfo> for FunctionInfoWire {
    fn from(f: FunctionInfo) -> Self {
        let procedure = f.kind == FunctionKind::Procedure;
        FunctionInfoWire {
            name: f.name,
            kind: if procedure {
                FunctionKind::Command
            } else {
                f.kind
            },
            args: f.args,
            returns: f.returns,
            description: f.description,
            schema: f.schema,
            language: f.language,
            procedure,
        }
    }
}

impl From<FunctionInfoWire> for FunctionInfo {
    fn from(w: FunctionInfoWire) -> Self {
        FunctionInfo {
            name: w.name,
            kind: if w.procedure {
                FunctionKind::Procedure
            } else {
                w.kind
            },
            args: w.args,
            returns: w.returns,
            description: w.description,
            schema: w.schema,
            language: w.language,
        }
    }
}

impl FunctionInfo {
    pub fn new(name: impl Into<String>, kind: FunctionKind) -> Self {
        FunctionInfo {
            name: name.into(),
            kind,
            args: String::new(),
            returns: String::new(),
            description: String::new(),
            schema: String::new(),
            language: String::new(),
        }
    }
    pub fn args(mut self, args: impl Into<String>) -> Self {
        self.args = args.into();
        self
    }
    pub fn returns(mut self, returns: impl Into<String>) -> Self {
        self.returns = returns.into();
        self
    }
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
    pub fn schema(mut self, schema: impl Into<String>) -> Self {
        self.schema = schema.into();
        self
    }
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = language.into();
        self
    }
}

/// Parses a static catalog, keeping the entries the server's `version` has.
///
/// One entry per line: `<kind> <name><args> [-> <returns>] [since=<v>]
/// [until=<v>]`, where `<kind>` is `s`, `a`, `w`, `t`, `o`, `c` or `p`
/// ([`FunctionKind::from_code`]), `<args>` starts at the first `(` (or the
/// first space for operators and commands) and runs up to ` -> ` or the
/// first ` since=` / ` until=`. `since` is the first version that has it and
/// `until` the first that no longer does. Blank lines and lines starting
/// with `#` are skipped. With no `version` (unknown), every entry is kept.
///
/// ```text
/// # MySQL
/// a count(expr) -> bigint
/// s json_value(json_doc, path) -> varchar since=8.0.21
/// o $dateTrunc since=5.0
/// c HSET key field value [field value ...] since=2.0.0
/// ```
pub fn parse_catalog(text: &str, version: Option<&str>) -> Vec<FunctionInfo> {
    let have = version.map(version_numbers).filter(|v| !v.is_empty());
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((code, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let Some(kind) = FunctionKind::from_code(code) else {
            continue;
        };
        let mut rest = rest.trim();
        let mut since = None;
        let mut until = None;
        // Trailing `since=` / `until=`, in either order.
        while let Some(at) = rest.rfind(char::is_whitespace) {
            let last = &rest[at + 1..];
            if let Some(v) = last.strip_prefix("since=") {
                since = Some(v);
            } else if let Some(v) = last.strip_prefix("until=") {
                until = Some(v);
            } else {
                break;
            }
            rest = rest[..at].trim_end();
        }
        if let Some(have) = &have {
            if since.is_some_and(|s| compare(have, &version_numbers(s)).is_lt()) {
                continue;
            }
            if until.is_some_and(|u| compare(have, &version_numbers(u)).is_ge()) {
                continue;
            }
        }
        let (sig, returns) = match rest.split_once(" -> ") {
            Some((s, r)) => (s.trim(), r.trim()),
            None => (rest, ""),
        };
        let split = match kind {
            FunctionKind::Operator | FunctionKind::Command => sig.find(char::is_whitespace),
            _ => sig.find('('),
        };
        let (name, args) = match split {
            Some(i) => (sig[..i].trim(), sig[i..].trim()),
            None => (sig, ""),
        };
        if name.is_empty() {
            continue;
        }
        out.push(FunctionInfo::new(name, kind).args(args).returns(returns));
    }
    out
}

/// The first dotted number in a version string: `PostgreSQL 16.2 on …` →
/// `[16, 2]`, `8.0.36-0ubuntu` → `[8, 0, 36]`, `v7.2.4` → `[7, 2, 4]`. Empty
/// when there is none.
pub fn version_numbers(version: &str) -> Vec<u32> {
    let bytes = version.as_bytes();
    let Some(start) = bytes.iter().position(u8::is_ascii_digit) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur: Option<u32> = None;
    for &b in &bytes[start..] {
        if b.is_ascii_digit() {
            let d = u32::from(b - b'0');
            cur = Some(cur.unwrap_or(0).saturating_mul(10).saturating_add(d));
        } else if b == b'.' && cur.is_some() {
            out.extend(cur.take());
        } else {
            break;
        }
    }
    out.extend(cur);
    out
}

/// Whether `version` is at least `min`, both as [`version_numbers`] reads
/// them. An unreadable `version` counts as new enough.
pub fn version_at_least(version: &str, min: &str) -> bool {
    let have = version_numbers(version);
    have.is_empty() || compare(&have, &version_numbers(min)).is_ge()
}

/// Compares versions component by component; missing components are 0.
fn compare(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    let n = a.len().max(b.len());
    for i in 0..n {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        match x.cmp(&y) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// The static catalogs shared by more than one driver crate (a dialect
/// reached both natively and through ODBC, say). Each text follows
/// [`parse_catalog`]; a crate whose catalog is its own keeps it in its own
/// folder.
pub mod shared {
    /// SQL Server (also Azure SQL and the legacy TDS driver).
    pub const MSSQL: &str = include_str!("functions/mssql.txt");
    /// SAP ASE / Sybase.
    pub const SYBASE: &str = include_str!("functions/sybase.txt");
    /// Oracle.
    pub const ORACLE: &str = include_str!("functions/oracle.txt");
    /// SQLite (also libSQL / Turso), for builds without
    /// `pragma_function_list`.
    pub const SQLITE: &str = include_str!("functions/sqlite.txt");
    /// The SQL standard's functions: the base for an engine reached through
    /// ODBC or Flight SQL with no catalog of its own. The ODBC scalar
    /// functions come from what the driver reports (SQLGetInfo,
    /// GetSqlInfo), not from here.
    pub const ANSI: &str = include_str!("functions/ansi.txt");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_line_is_read_whole() {
        let c = parse_catalog(
            "# comment\n\
             a count(expr) -> bigint\n\
             s json_value(json_doc, path) -> varchar since=8.0.21\n\
             s old_password(str) until=5.7.5\n\
             o $dateTrunc since=5.0\n\
             c HSET key field value [field value ...] since=2.0.0\n\
             w row_number()\n\
             \n\
             x junk\n",
            None,
        );
        assert_eq!(c.len(), 6);
        assert_eq!(c[0].name, "count");
        assert_eq!(c[0].args, "(expr)");
        assert_eq!(c[0].returns, "bigint");
        assert_eq!(c[0].kind, FunctionKind::Aggregate);
        assert_eq!(c[1].args, "(json_doc, path)");
        assert_eq!(c[3].name, "$dateTrunc");
        assert_eq!(c[3].args, "");
        assert_eq!(c[4].name, "HSET");
        assert_eq!(c[4].args, "key field value [field value ...]");
        assert_eq!(c[5].args, "()");
        assert!(c.iter().all(|f| f.description.is_empty()));
    }

    #[test]
    fn the_servers_version_filters_the_catalog() {
        let text = "s a() since=8.0.21\ns b() until=5.7.5\ns c()\n";
        let names = |v| {
            parse_catalog(text, v)
                .into_iter()
                .map(|f| f.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Some("8.0.36-0ubuntu")), ["a", "c"]);
        assert_eq!(names(Some("8.0.20")), ["c"]);
        assert_eq!(names(Some("5.7.4")), ["b", "c"]);
        assert_eq!(names(Some("")), ["a", "b", "c"]);
        assert_eq!(names(None), ["a", "b", "c"]);
    }

    #[test]
    fn versions_are_read_from_banners() {
        assert_eq!(version_numbers("PostgreSQL 16.2 on aarch64"), [16, 2]);
        assert_eq!(version_numbers("v7.2.4"), [7, 2, 4]);
        assert_eq!(version_numbers("Oracle Database 23ai"), [23]);
        assert!(version_numbers("unknown").is_empty());
        assert!(version_at_least("8.0.36", "8.0.21"));
        assert!(!version_at_least("8.0", "8.0.21"));
        assert!(version_at_least("8.0.21", "8.0.21"));
        assert!(version_at_least("?", "9"));
    }

    #[test]
    fn a_procedure_travels_as_a_kind_older_apps_know() {
        // An app older than `Procedure` can't read that kind (a decode error
        // drops the whole driver host or Bastion channel): a procedure goes
        // as `command`, which no SQL editor offers, plus a flag new apps read.
        let p = FunctionInfo::new("cerrar_mes", FunctionKind::Procedure)
            .args("(p_mes date)")
            .schema("public");
        let wire = serde_json::to_value(&p).unwrap();
        assert_eq!(wire["kind"], "command");
        assert_eq!(wire["procedure"], true);
        let back: FunctionInfo = serde_json::from_value(wire).unwrap();
        assert_eq!(back, p);
        // Everything else travels as before, without the flag.
        let f = serde_json::to_value(FunctionInfo::new("upper", FunctionKind::Scalar)).unwrap();
        assert_eq!(f["kind"], "scalar");
        assert!(f.get("procedure").is_none());
        let c: FunctionInfo = serde_json::from_str(r#"{"name":"HSET","kind":"command"}"#).unwrap();
        assert_eq!(c.kind, FunctionKind::Command);
    }

    #[test]
    fn a_kind_from_a_newer_driver_reads_as_unknown() {
        let f: FunctionInfo =
            serde_json::from_str(r#"{"name":"x","kind":"some_future_kind"}"#).unwrap();
        assert_eq!(f.kind, FunctionKind::Unknown);
    }

    #[test]
    fn procedure_is_a_kind_of_its_own() {
        assert_eq!(
            serde_json::to_string(&FunctionKind::Procedure).unwrap(),
            "\"procedure\""
        );
        assert_eq!(FunctionKind::from_code("p"), Some(FunctionKind::Procedure));
        let c = parse_catalog("p cerrar_mes(p_mes date)", None);
        assert_eq!(c[0].kind, FunctionKind::Procedure);
        assert_eq!(c[0].name, "cerrar_mes");
        assert_eq!(c[0].args, "(p_mes date)");
    }

    #[test]
    fn param_modes_read_from_catalog_words() {
        assert_eq!(ParamMode::from_sql(" in "), ParamMode::In);
        assert_eq!(ParamMode::from_sql(""), ParamMode::In);
        assert_eq!(ParamMode::from_sql("OUT"), ParamMode::Out);
        assert_eq!(ParamMode::from_sql("IN OUT"), ParamMode::InOut);
        assert_eq!(ParamMode::from_sql("in/out"), ParamMode::InOut);
        assert_eq!(ParamMode::from_sql("INOUT"), ParamMode::InOut);
        assert_eq!(ParamMode::from_sql("VARIADIC"), ParamMode::Variadic);
        assert_eq!(
            serde_json::to_string(&ParamMode::InOut).unwrap(),
            "\"in_out\""
        );
    }

    #[test]
    fn rows_group_into_signatures() {
        let r = |o, p, n, t| ParamRow {
            overload: o,
            position: p,
            name: n,
            data_type: t,
            mode: ParamMode::In,
            has_default: false,
        };
        let s = signatures_from_rows([
            r("f_2", Some(2), "b", "text"),
            r("f_2", Some(0), "", "int"),
            r("f_2", Some(1), "a", "int"),
            r("f_1", None, "", ""),
        ]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].returns, "int");
        assert_eq!(
            s[0].params
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(s[1], RoutineSignature::default());
    }

    #[test]
    fn a_signature_reads_with_missing_fields() {
        let s: RoutineSignature = serde_json::from_str(r#"{"params":[{"name":"@a"}]}"#).unwrap();
        assert_eq!(s.params[0].mode, ParamMode::In);
        assert!(!s.params[0].has_default);
        assert_eq!(s.params[0].data_type, "");
        assert_eq!(s.returns, "");
    }

    #[test]
    fn the_shared_catalogs_parse() {
        for text in [
            shared::MSSQL,
            shared::SYBASE,
            shared::ORACLE,
            shared::SQLITE,
            shared::ANSI,
        ] {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                assert_eq!(parse_catalog(line, None).len(), 1, "unreadable: {line}");
            }
        }
    }
}
