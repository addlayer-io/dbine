//! GreptimeDB: `greptime_private.slow_queries`, with a row per run that took
//! longer than the server's threshold. It has no normalized text or hash.

use super::{num, plan_of_sample, refused};
use crate::session::{at, lit, MySqlSession};
use dbine_driver::sql::without_values;
use dbine_driver::statement_runs::{statement_id, top_of_runs, StatementRun};
use dbine_driver::{
    Error, Result, StatementPlan, StatementPlanRef, TopStatements, TopStatementsOptions,
    TopStatementsSupport,
};

const TABLE: &str = "greptime_private.slow_queries";

/// Runs read at most, the latest first.
const MAX_RUNS: usize = 20_000;
/// Characters read of a statement at most: a load's values can take
/// megabytes.
const MAX_TEXT: usize = 4_000;

pub(super) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: true,
    waits: false,
    plans: true,
    force_plan: false,
};

fn runs_sql(opts: &TopStatementsOptions) -> String {
    let mut filter = String::new();
    for (op, at) in [(">=", opts.from), ("<", opts.to)] {
        if let Some(ms) = at {
            filter.push_str(&format!(" AND `timestamp` {op} to_timestamp_millis({ms})"));
        }
    }
    if let Some(db) = opts.database.as_deref().filter(|d| !d.is_empty()) {
        filter.push_str(&format!(" AND schema_name = {}", lit(db)));
    }
    format!(
        "SELECT substr(query, 1, {MAX_TEXT}), schema_name, cost, CAST(CAST(`timestamp` AS TIMESTAMP(3)) AS BIGINT)
           FROM {TABLE}
          WHERE query <> ''{filter}
          ORDER BY `timestamp` DESC LIMIT {MAX_RUNS}"
    )
}

async fn runs(s: &mut MySqlSession, opts: &TopStatementsOptions) -> Result<Vec<StatementRun>> {
    Ok(s.rows(&runs_sql(opts))
        .await?
        .iter()
        .filter_map(|r| {
            Some(StatementRun {
                text: at(r, 0)?,
                database: at(r, 1).filter(|d| !d.is_empty()),
                ms: num(r, 2)?,
                started: num(r, 3).map(|n| n as i64),
                ..Default::default()
            })
        })
        .collect())
}

pub(super) async fn read(
    s: &mut MySqlSession,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: TABLE.into(),
        support: SUPPORT,
        ..Default::default()
    };
    out.read_at = s
        .rows("SELECT CAST(CAST(now() AS TIMESTAMP(3)) AS BIGINT)")
        .await?
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| n as i64);
    out.notes.push(
        "GreptimeDB sólo guarda las consultas lentas: las que pasan el umbral slow_query.threshold de su configuración, 30 segundos si no se cambió."
            .into(),
    );
    // The first slow query creates it.
    let there = s
        .rows(
            "SELECT table_name FROM information_schema.tables
              WHERE table_schema = 'greptime_private' AND table_name = 'slow_queries'",
        )
        .await?;
    if there.is_empty() {
        out.notes.push(
            "Todavía no hay una tabla greptime_private.slow_queries: ninguna consulta pasó el umbral, o el registro de consultas lentas está apagado o va a un archivo."
                .into(),
        );
        return Ok(out);
    }
    let runs = match runs(s, opts).await {
        Ok(runs) => runs,
        Err(e) => {
            return refused(out, e, |e| {
                format!(
                    "No se pudo leer {TABLE} ({e}); hace falta permiso de lectura sobre esa tabla."
                )
            })
        }
    };
    if runs.len() == MAX_RUNS {
        out.notes.push(format!(
            "El período tiene más ejecuciones de las que se leen: son las últimas {MAX_RUNS}."
        ));
    }
    let dialect = s.dialect().await;
    out.statements = top_of_runs(runs, &dialect, opts);
    out.since = s
        .optional_rows(&format!(
            "SELECT CAST(CAST(MIN(`timestamp`) AS TIMESTAMP(3)) AS BIGINT) FROM {TABLE}"
        ))
        .await
        .first()
        .and_then(|r| num(r, 0))
        .map(|n| n as i64);
    Ok(out)
}

/// The plan the statement's last run would have now.
pub(super) async fn plan(s: &mut MySqlSession, which: &StatementPlanRef) -> Result<StatementPlan> {
    let opts = TopStatementsOptions {
        database: which.database.clone(),
        ..Default::default()
    };
    let dialect = s.dialect().await;
    let sample = runs(s, &opts)
        .await?
        .into_iter()
        .find(|r| statement_id(&without_values(&r.text, &dialect)) == which.statement)
        .ok_or_else(|| Error::Query("el servidor ya no tiene esa consulta".into()))?;
    if sample.text.chars().count() >= MAX_TEXT {
        return Err(Error::Unsupported(
            "la consulta es demasiado larga para estimar su plan".into(),
        ));
    }
    plan_of_sample(s, &sample.text, which.database.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_read_is_bounded_and_quoted() {
        let sql = runs_sql(&TopStatementsOptions {
            from: Some(1_767_000_000_999),
            database: Some("o'b".into()),
            ..Default::default()
        });
        assert!(sql.contains("`timestamp` >= to_timestamp_millis(1767000000999)"));
        assert!(sql.contains("schema_name = 'o''b'") && sql.contains("LIMIT 20000"));
        assert!(sql.contains("substr(query, 1, 4000)"));
    }
}
