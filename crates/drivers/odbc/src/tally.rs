//! Adds up the rows an engine's statement cache or query log gives into
//! [`TopStatement`]s: by the engine's own hash of the statement without its
//! values, or by that text where it has none. SAP HANA's driver includes
//! this file too.

use dbine_driver::sql::{without_values, ScriptDialect};
use dbine_driver::statement_runs::statement_id;
use dbine_driver::{
    StatementWait, TopStatement, TopStatementsOptions, TopStatementsOrder, UsedPlan,
};
use std::collections::HashMap;

/// A cache entry (many runs) or a log entry (one).
#[derive(Debug, Clone, Default)]
pub struct Entry {
    /// The engine's hash of the statement, its values aside.
    pub id: Option<String>,
    /// As the engine keeps it.
    pub text: String,
    pub database: Option<String>,
    pub runs: u64,
    pub ms: f64,
    pub max_ms: Option<f64>,
    pub cpu_ms: Option<f64>,
    pub rows: Option<f64>,
    pub rows_examined: Option<f64>,
    pub logical_reads: Option<f64>,
    pub physical_reads: Option<f64>,
    /// Epoch ms.
    pub last_run: Option<i64>,
    pub waits: Vec<StatementWait>,
    pub plan: Option<String>,
}

fn add(sum: &mut Option<f64>, v: Option<f64>) {
    if let Some(v) = v {
        *sum = Some(sum.unwrap_or(0.0) + v);
    }
}

/// The statements in the options' order, up to their limit. `complete`: no
/// run of the period was left out, so percentiles mean something.
pub fn top(
    entries: Vec<Entry>,
    dialect: &ScriptDialect,
    complete: bool,
    opts: &TopStatementsOptions,
) -> Vec<TopStatement> {
    type Found = (TopStatement, Vec<f64>);
    let mut found: HashMap<(String, Option<String>), Found> = HashMap::new();
    for e in entries.into_iter().filter(|e| e.runs > 0) {
        let text = without_values(&e.text, dialect);
        if text.is_empty() {
            continue;
        }
        let id = e.id.unwrap_or_else(|| statement_id(&text));
        let (t, times) = found
            .entry((id, e.database))
            .or_insert_with_key(|(id, database)| {
                let t = TopStatement {
                    id: id.clone(),
                    text,
                    database: database.clone(),
                    ..Default::default()
                };
                (t, Vec::new())
            });
        t.runs += e.runs;
        t.total_ms += e.ms;
        let longest = e.max_ms.or((e.runs == 1).then_some(e.ms));
        t.max_ms = match (t.max_ms, longest) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        if e.runs == 1 {
            times.push(e.ms);
        }
        add(&mut t.cpu_ms, e.cpu_ms);
        add(&mut t.rows, e.rows);
        add(&mut t.rows_examined, e.rows_examined);
        add(&mut t.logical_reads, e.logical_reads);
        add(&mut t.physical_reads, e.physical_reads);
        t.last_run = t.last_run.max(e.last_run);
        for w in e.waits.into_iter().filter(|w| w.ms > 0.0) {
            match t.waits.iter_mut().find(|x| x.name == w.name) {
                Some(x) => x.ms += w.ms,
                None => t.waits.push(w),
            }
        }
        if let Some(id) = e.plan {
            let at = t.plans.iter().position(|p| p.id == id).unwrap_or_else(|| {
                t.plans.push(UsedPlan {
                    id,
                    ..Default::default()
                });
                t.plans.len() - 1
            });
            let p = &mut t.plans[at];
            p.runs += e.runs;
            p.total_ms += e.ms;
            add(&mut p.logical_reads, e.logical_reads);
            p.last_used = p.last_used.max(e.last_run);
        }
    }
    let mut list: Vec<TopStatement> = found
        .into_values()
        .map(|(mut t, mut times)| {
            if complete && times.len() as u64 == t.runs {
                times.sort_by(f64::total_cmp);
                t.p95_ms = times.get((times.len() * 95).div_ceil(100) - 1).copied();
            }
            t.waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
            t.plans.sort_by(|a, b| {
                b.runs
                    .cmp(&a.runs)
                    .then(b.total_ms.total_cmp(&a.total_ms))
                    .then(a.id.cmp(&b.id))
            });
            t
        })
        .collect();
    let by = |t: &TopStatement| match opts.order_by {
        TopStatementsOrder::Total => t.total_ms,
        TopStatementsOrder::Mean => t.total_ms / t.runs as f64,
        TopStatementsOrder::Cpu => t.cpu_ms.unwrap_or(-1.0),
        TopStatementsOrder::Reads => t.logical_reads.or(t.rows_examined).unwrap_or(-1.0),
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

    fn entry(text: &str, runs: u64, ms: f64, plan: &str) -> Entry {
        Entry {
            text: text.into(),
            runs,
            ms,
            logical_reads: Some(ms * 10.0),
            plan: Some(plan.into()),
            ..Default::default()
        }
    }

    #[test]
    fn entries_with_other_values_add_up_and_keep_their_plans() {
        let list = vec![
            entry("SELECT a FROM t WHERE b = 'ana'", 2, 10.0, "p1"),
            entry("SELECT a FROM t WHERE b = 'eva'", 3, 30.0, "p2"),
            entry("SELECT a FROM t WHERE b = 'leo'", 1, 1.0, "p2"),
            entry("SELECT 1", 1, 500.0, "p3"),
            entry("SELECT never", 0, 900.0, "p4"),
        ];
        let d = ScriptDialect::generic();
        let top_list = top(list.clone(), &d, true, &Default::default());
        assert_eq!(top_list.len(), 2);
        assert_eq!(
            (top_list[0].text.as_str(), top_list[0].p95_ms),
            ("SELECT ?", Some(500.0))
        );
        let t = &top_list[1];
        assert_eq!(t.text, "SELECT a FROM t WHERE b = ?");
        assert_eq!((t.runs, t.total_ms, t.p95_ms), (6, 41.0, None));
        assert_eq!((t.logical_reads, t.cpu_ms), (Some(410.0), None));
        let plans: Vec<_> = t.plans.iter().map(|p| (p.id.as_str(), p.runs)).collect();
        assert_eq!(plans, [("p2", 4), ("p1", 2)]);

        let runs = TopStatementsOptions {
            order_by: TopStatementsOrder::Runs,
            limit: 1,
            ..Default::default()
        };
        assert_eq!(top(list, &d, true, &runs)[0].runs, 6);
    }

    #[test]
    fn the_engines_hash_is_the_id_and_a_partial_read_has_no_percentile() {
        let mut a = entry("SELECT 1", 1, 5.0, "p");
        a.id = Some("77".into());
        let t = &top(
            vec![a.clone(), a],
            &ScriptDialect::generic(),
            false,
            &Default::default(),
        )[0];
        assert_eq!((t.id.as_str(), t.runs), ("77", 2));
        assert_eq!((t.p95_ms, t.max_ms), (None, Some(5.0)));
    }
}
