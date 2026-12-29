//! "Consultas costosas" for IoTDB (and TimechoDB) from
//! `information_schema.current_queries` (2.0.8 and later): a row per query,
//! the finished ones for as long as `query_cost_stat_window` says (minutes;
//! 0, the default, keeps none). Only the table model reads it, but it lists
//! both models' queries. It has no normalized text, so runs are added up by
//! their text without values, and no database.

use crate::{status, IotDbSession, Precision};
use dbine_driver::sql::{name_tokens, ScriptDialect};
use dbine_driver::statement_runs::{top_of_runs, StatementRun};
use dbine_driver::{Error, Result, TopStatements, TopStatementsOptions, TopStatementsSupport};
use serde_json::{json, Value as J};

const QUERIES: &str = "SELECT start_time, cost_time, substring(statement, 1, 4000) AS statement \
    FROM information_schema.current_queries WHERE state = 'FINISHED' \
    ORDER BY start_time DESC LIMIT 10000";
/// The limit of [`QUERIES`].
const RUNS: usize = 10_000;

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: false,
    force_plan: false,
};

/// The tree model takes `"…"` as a string and the table model as a name,
/// and the row doesn't say which it was: none of them is shown.
fn without_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut end = 0;
    for t in name_tokens(text, &ScriptDialect::generic()) {
        if text[t.start..].starts_with('"') {
            out.push_str(&text[end..t.start]);
            out.push('?');
            end = t.end;
        }
    }
    out.push_str(&text[end..]);
    out
}

/// The table model's answer: rows of [`QUERIES`]' columns. `cost_time` is in
/// seconds.
fn runs(v: &J, precision: Precision) -> Vec<StatementRun> {
    let per_ms = match precision {
        Precision::Ms => 1,
        Precision::Us => 1000,
        Precision::Ns => 1_000_000,
    };
    v.get("values")
        .and_then(J::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some(StatementRun {
                text: without_quoted(r.get(2)?.as_str()?),
                started: r.get(0)?.as_i64().map(|t| t.div_euclid(per_ms)),
                ms: r.get(1)?.as_f64()? * 1000.0,
                ..Default::default()
            })
        })
        .collect()
}

impl IotDbSession {
    pub(crate) async fn read_top_statements(
        &self,
        opts: &TopStatementsOptions,
    ) -> Result<TopStatements> {
        let mut out = TopStatements {
            source: "information_schema.current_queries".into(),
            support: SUPPORT,
            ..Default::default()
        };
        let body = json!({ "database": "information_schema", "sql": QUERIES });
        let read = self
            .post_at("/rest/table/v1/query", body)
            .await
            .and_then(|v| match status(&v) {
                Some((_, m)) => Err(Error::Query(m)),
                None => Ok(v),
            });
        let v = match read {
            Ok(v) => v,
            Err(e @ (Error::Query(_) | Error::AuthFailed(_))) => {
                out.notes.push(format!(
                    "No se pudo leer information_schema.current_queries ({e}): hace falta IoTDB 2.0.8 o posterior."
                ));
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        out.notes.push(
            "IoTDB guarda las consultas terminadas solo durante los minutos que indica query_cost_stat_window (0, el valor por omisión, no guarda ninguna), sin indicar la base. Sin el privilegio SYSTEM se ven solo las propias."
                .into(),
        );
        let runs: Vec<StatementRun> = runs(&v, self.precision);
        out.since = runs.iter().filter_map(|r| r.started).min();
        if runs.len() == RUNS {
            out.notes
                .push(format!("Se leyeron solo las últimas {RUNS} consultas."));
        }
        let inside = runs.into_iter().filter(|r| {
            let at = r.started.unwrap_or(0);
            opts.from.is_none_or(|f| at >= f) && opts.to.is_none_or(|t| at < t)
        });
        out.statements = top_of_runs(inside, &ScriptDialect::generic(), opts);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_runs_in_the_servers_precision() {
        let v = json!({
            "column_names": ["start_time", "cost_time", "statement"],
            "data_types": ["TIMESTAMP", "FLOAT", "STRING"],
            "values": [[1_798_560_781_587_123i64, 0.25, "select * from root.a.** where s1 > 5"],
                       [null, null, "x"]],
        });
        let r = runs(&v, Precision::Us);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].started, r[0].ms), (Some(1_798_560_781_587), 250.0));
        let top = top_of_runs(
            r,
            &ScriptDialect::generic(),
            &TopStatementsOptions {
                limit: 5,
                ..Default::default()
            },
        );
        assert_eq!(top[0].text, "select * from root.a.** where s1 > ?");
    }

    #[test]
    fn both_kinds_of_quotes_hide_their_values() {
        let shown = |q: &str| {
            let run = StatementRun {
                text: without_quoted(q),
                ..Default::default()
            };
            let d = ScriptDialect::generic();
            top_of_runs([run], &d, &Default::default())[0].text.clone()
        };
        for (q, t) in [
            (
                r#"select s1 from root.`a"b`.d where s1 = "it's" and s2 = 'say "x"'"#,
                r#"select s1 from root.`a"b`.d where s1 = ? and s2 = ?"#,
            ),
            // A backslash escapes nothing here.
            (
                r#"select 1 where a = "x\" and b = "secret""#,
                "select ? where a = ? and b = ?",
            ),
            (
                r#"select 1 where a = "x""y" and b = 'p'"#,
                "select ? where a = ? and b = ?",
            ),
            // Cut inside a string.
            (
                r#"select s1 from root.a where s1 = "it's sec"#,
                "select s1 from root.a where s1 = ?",
            ),
        ] {
            assert_eq!(shown(q), t);
        }
    }

    #[test]
    fn the_read_is_bounded() {
        assert!(QUERIES.contains("substring(statement, 1, 4000)"));
        assert!(QUERIES.ends_with(&format!("LIMIT {RUNS}")));
    }
}
