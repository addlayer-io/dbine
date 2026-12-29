//! For [`crate::Session::top_statements`] on engines whose history has a row
//! per run and no normalized text or hash: the runs, read by the driver for a
//! period, added up by their text without values.

use crate::sql::{without_values, ScriptDialect};
use crate::top_statements::{
    StatementPlanRef, StatementWait, TopStatement, TopStatementsOptions, TopStatementsOrder,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// One finished run of a statement.
#[derive(Debug, Clone, Default)]
pub struct StatementRun {
    /// The engine's id of the run, to ask for its plan. Empty: none.
    pub id: String,
    /// As it was written.
    pub text: String,
    pub database: Option<String>,
    /// Epoch ms.
    pub started: Option<i64>,
    pub ms: f64,
    pub cpu_ms: Option<f64>,
    pub rows: Option<f64>,
    pub rows_examined: Option<f64>,
    pub waits: Vec<StatementWait>,
}

/// The id [`top_of_runs`] gives a text without values.
pub fn statement_id(text: &str) -> String {
    Sha256::digest(text.as_bytes())[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The latest of `runs` that belongs to a statement [`top_of_runs`] gave.
pub fn last_run_of(
    which: &StatementPlanRef,
    runs: impl IntoIterator<Item = StatementRun>,
    dialect: &ScriptDialect,
) -> Option<StatementRun> {
    runs.into_iter()
        .filter(|r| {
            r.database == which.database
                && statement_id(&without_values(&r.text, dialect)) == which.statement
        })
        .max_by_key(|r| r.started)
}

/// A UTC timestamp as the servers write it (`2024-01-31T10:00:00.123456Z`,
/// `2024-01-31 10:00:00`) in epoch ms.
pub fn epoch_ms(t: &str) -> Option<i64> {
    let t = t.trim().trim_end_matches('Z');
    let (date, time) = t.split_once(['T', ' '])?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut h = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (h.next()??, h.next()??, h.next()??);
    let ms: i64 = format!("{:0<3}", frac.chars().take(3).collect::<String>())
        .parse()
        .ok()?;
    // Days since 1970-01-01 from a civil date (H. Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + hh) * 60 + mm) * 60_000 + ss * 1000 + ms)
}

fn add(sum: &mut Option<f64>, v: Option<f64>) {
    if let Some(v) = v {
        *sum = Some(sum.unwrap_or(0.0) + v);
    }
}

/// The statements of `runs` in the options' order, up to their limit. The
/// period and the database are the driver's to filter.
pub fn top_of_runs(
    runs: impl IntoIterator<Item = StatementRun>,
    dialect: &ScriptDialect,
    opts: &TopStatementsOptions,
) -> Vec<TopStatement> {
    let mut found: HashMap<(String, Option<String>), (TopStatement, Vec<f64>)> = HashMap::new();
    for run in runs {
        let text = without_values(&run.text, dialect);
        if text.is_empty() {
            continue;
        }
        let (t, times) =
            found
                .entry((text, run.database))
                .or_insert_with_key(|(text, database)| {
                    let t = TopStatement {
                        id: statement_id(text),
                        text: text.clone(),
                        database: database.clone(),
                        ..Default::default()
                    };
                    (t, Vec::new())
                });
        t.runs += 1;
        t.total_ms += run.ms;
        times.push(run.ms);
        add(&mut t.cpu_ms, run.cpu_ms);
        add(&mut t.rows, run.rows);
        add(&mut t.rows_examined, run.rows_examined);
        t.last_run = t.last_run.max(run.started);
        for w in run.waits.into_iter().filter(|w| w.ms > 0.0) {
            match t.waits.iter_mut().find(|x| x.name == w.name) {
                Some(x) => x.ms += w.ms,
                None => t.waits.push(w),
            }
        }
    }
    let mut list: Vec<TopStatement> = found
        .into_values()
        .map(|(mut t, mut times)| {
            times.sort_by(f64::total_cmp);
            t.max_ms = times.last().copied();
            t.p95_ms = times
                .get((times.len() * 95).div_ceil(100).saturating_sub(1))
                .copied();
            t.waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
            t
        })
        .collect();
    let by = |t: &TopStatement| match opts.order_by {
        TopStatementsOrder::Total => t.total_ms,
        TopStatementsOrder::Mean => t.total_ms / t.runs as f64,
        TopStatementsOrder::Cpu => t.cpu_ms.unwrap_or(-1.0),
        TopStatementsOrder::Reads => t.rows_examined.unwrap_or(-1.0),
        TopStatementsOrder::Runs => t.runs as f64,
    };
    list.sort_by(|a, b| {
        by(b)
            .total_cmp(&by(a))
            .then(b.total_ms.total_cmp(&a.total_ms))
            .then(a.id.cmp(&b.id))
    });
    list.truncate(opts.limit() as usize);
    list
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::top_statements::WaitCategory;

    fn run(text: &str, ms: f64, started: i64) -> StatementRun {
        StatementRun {
            text: text.into(),
            ms,
            started: Some(started),
            ..Default::default()
        }
    }

    #[test]
    fn runs_that_differ_in_their_values_are_one_statement() {
        let mut waited = run("SELECT a FROM t WHERE b = 'ana'", 30.0, 9);
        waited.cpu_ms = Some(4.0);
        waited.waits = vec![StatementWait {
            category: WaitCategory::Lock,
            name: "queue".into(),
            ms: 2.0,
        }];
        let runs = vec![
            run("SELECT a FROM t WHERE b = 'eva' -- x", 10.0, 5),
            waited.clone(),
            waited,
            run("SELECT 1", 50.0, 7),
            run("  ", 99.0, 7),
        ];
        let d = ScriptDialect::generic();
        let top = top_of_runs(runs.clone(), &d, &Default::default());
        assert_eq!(top.len(), 2);
        let t = &top[0];
        assert_eq!(t.text, "SELECT a FROM t WHERE b = ?");
        assert_eq!((t.runs, t.total_ms, t.max_ms), (3, 70.0, Some(30.0)));
        assert_eq!((t.cpu_ms, t.rows, t.last_run), (Some(8.0), None, Some(9)));
        assert_eq!((t.waits.len(), t.waits[0].ms), (1, 4.0));
        let which = StatementPlanRef {
            statement: t.id.clone(),
            ..Default::default()
        };
        let last = last_run_of(&which, runs.clone(), &d).unwrap();
        assert_eq!(last.started, Some(9));

        let mean = TopStatementsOptions {
            order_by: TopStatementsOrder::Mean,
            limit: 1,
            ..Default::default()
        };
        let top = top_of_runs(runs, &d, &mean);
        assert_eq!((top.len(), top[0].text.as_str()), (1, "SELECT ?"));
    }

    #[test]
    fn timestamps_in_the_servers_spellings() {
        assert_eq!(epoch_ms("1970-01-02T00:00:01.5Z"), Some(86_401_500));
        assert_eq!(
            epoch_ms("2026-12-29T14:40:36.611113803Z"),
            Some(1_798_555_236_611)
        );
        assert_eq!(epoch_ms("2024-02-29 10:00:00"), Some(1_709_200_800_000));
        assert_eq!(epoch_ms("hoy"), None);
    }

    #[test]
    fn the_same_text_in_two_databases_is_two_statements() {
        let on = |db: &str| StatementRun {
            database: Some(db.into()),
            ..run("SELECT 1", 1.0, 1)
        };
        let top = top_of_runs(
            [on("a"), on("b")],
            &ScriptDialect::generic(),
            &Default::default(),
        );
        assert_eq!(top.len(), 2);
    }
}
