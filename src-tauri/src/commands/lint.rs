//! "Calidad de código": the query editor's linter (see `crate::lint`). Text
//! analysis only: nothing reaches the database.

use crate::commands::query::Utf16;
use crate::commands::schema::driver_of;
use crate::error::CommandResult;
use crate::lint::{self, Grammar, Profile, Rule, Severity, RULES};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tauri::State;

#[derive(Deserialize)]
pub struct LintArgs {
    pub connection_id: String,
    pub sql: String,
    /// The `syntax` rule is off in Settings: the parse is skipped.
    #[serde(default)]
    pub skip_syntax: bool,
}

/// A problem for the editor: offsets are JS string (UTF-16) indices.
#[derive(Serialize, Debug)]
pub struct LintFinding {
    pub rule: &'static str,
    pub severity: Severity,
    pub start: usize,
    pub end: usize,
    /// 1-based line of `start`.
    pub line: u32,
    /// Values the message shows (`{{fn}}`, `{{table}}`…).
    pub params: BTreeMap<&'static str, String>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn lint_script(
    state: State<'_, AppState>,
    args: LintArgs,
) -> CommandResult<Vec<LintFinding>> {
    let driver = driver_of(&state, &args.connection_id)?;
    let profile = Profile::of(driver.info(), driver.script_dialect());
    let grammar = if args.skip_syntax {
        None
    } else {
        Grammar::for_engine(driver.info().id)
    };
    // The parse can take a while on a long script: off the async workers.
    let sql = args.sql;
    match tauri::async_runtime::spawn_blocking(move || findings(&sql, profile, grammar)).await {
        Ok(found) => Ok(found),
        Err(e) => {
            tracing::warn!("lint_script: {e}");
            Ok(Vec::new())
        }
    }
}

/// Every rule, for Settings.
#[tauri::command]
pub async fn lint_rules() -> CommandResult<&'static [Rule]> {
    Ok(RULES)
}

fn findings(sql: &str, profile: Profile, grammar: Option<Grammar>) -> Vec<LintFinding> {
    let pos = Utf16::new(sql);
    let mut line = 1u32;
    let mut at = 0usize;
    lint::lint_with(sql, profile, grammar)
        .into_iter()
        .map(|f| {
            // Findings come in text order: count newlines once.
            line += sql.as_bytes()[at..f.start.max(at)]
                .iter()
                .filter(|&&c| c == b'\n')
                .count() as u32;
            at = f.start.max(at);
            LintFinding {
                rule: f.rule,
                severity: lint::severity(f.rule),
                start: pos.at(f.start),
                end: pos.at(f.end),
                line,
                params: f.params.into_iter().collect(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_are_utf16_and_lines_count() {
        let p = Profile::of(
            dbine_drivers::find("postgres").unwrap().info(),
            dbine_drivers::find("postgres").unwrap().script_dialect(),
        );
        let f = findings("select 'ñandú😀';\n\nselect * from t", p, None);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].rule, "select-star");
        assert_eq!(f[0].line, 3);
        // 'ñandú😀' is 9 UTF-16 units and 13 bytes.
        let star = "select 'ñandú😀';\n\nselect ".encode_utf16().count();
        assert_eq!((f[0].start, f[0].end), (star, star + 1));
    }

    #[test]
    fn the_engine_brings_its_grammar_unless_skipped() {
        let pg = dbine_drivers::find("postgres").unwrap();
        let p = Profile::of(pg.info(), pg.script_dialect());
        let f = findings("select 'ñ', from t", p, Grammar::for_engine("postgres"));
        // UTF-16 offsets.
        assert_eq!((f[0].rule, f[0].start, f[0].end), ("syntax", 12, 16));
        assert!(findings("select 'ñ', from t", p, None)
            .iter()
            .all(|f| f.rule != "syntax"));
        assert!(
            !serde_json::from_str::<LintArgs>(r#"{"connection_id":"c","sql":"x"}"#)
                .unwrap()
                .skip_syntax
        );
    }

    /// Each engine gets the rules of its family.
    #[test]
    fn engines_map_to_their_profile() {
        use crate::lint::Flavor;
        let profile = |id: &str| {
            let d = dbine_drivers::find(id).unwrap();
            Profile::of(d.info(), d.script_dialect())
        };
        assert!(matches!(
            profile("sqlserver"),
            Profile::Sql(_, Flavor::Tsql)
        ));
        assert!(matches!(
            profile("postgres"),
            Profile::Sql(_, Flavor::Postgres)
        ));
        assert!(matches!(profile("mysql"), Profile::Sql(_, Flavor::Mysql)));
        assert!(matches!(profile("oracle"), Profile::Sql(_, Flavor::Oracle)));
        assert!(matches!(
            profile("influxdb1"),
            Profile::Sql(_, Flavor::Influxql)
        ));
        assert!(matches!(
            profile("sqlite"),
            Profile::Sql(_, Flavor::Generic)
        ));
        assert!(matches!(profile("cassandra"), Profile::Cql(_)));
        assert_eq!(profile("mongodb"), Profile::Mongodb);
        assert_eq!(profile("couchdb"), Profile::Couchdb);
        assert_eq!(profile("elasticsearch"), Profile::Search);
        assert_eq!(profile("solr"), Profile::Search);
        assert_eq!(profile("redis"), Profile::Redis);
        assert_eq!(profile("etcd"), Profile::Etcd);
        assert_eq!(profile("neo4j"), Profile::Cypher);
        // HelixDB's console: Cypher, SQL and native queries, each unit its
        // own rules.
        assert_eq!(profile("helixdb"), Profile::Helixdb);
        assert_eq!(profile("influxdb"), Profile::None);
        // The vector engines: their own consoles' rules.
        assert_eq!(profile("qdrant"), Profile::Qdrant);
        assert_eq!(profile("chroma"), Profile::Chroma);
        assert_eq!(profile("milvus"), Profile::Milvus);
        assert_eq!(profile("pinecone"), Profile::Pinecone);
        assert_eq!(profile("weaviate"), Profile::Weaviate);
        assert_eq!(profile("ahnlich"), Profile::Ahnlich);
        assert_eq!(profile("ahnlich-ai"), Profile::Ahnlich);
        assert!(matches!(
            profile("lancedb"),
            Profile::Sql(_, Flavor::Lancedb)
        ));
        assert!(matches!(
            profile("duckdb"),
            Profile::Sql(_, Flavor::Generic)
        ));
    }

    /// The engine → rule groups mapping, printed for the report:
    /// `cargo test -p dbine lint_mapping -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn lint_mapping() {
        for d in dbine_drivers::all() {
            let i = d.info();
            println!(
                "{}\t{:?}\t{}\t{:?}",
                i.id,
                i.language,
                i.dialect,
                Profile::of(i, d.script_dialect())
            );
        }
    }
}
