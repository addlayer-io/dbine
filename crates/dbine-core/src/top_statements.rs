//! "Consultas costosas" where the engine only keeps running totals: DBine
//! keeps snapshots of them and a period is the difference between two. Also
//! what counts as "got worse".
//!
//! Snapshots hold ids and figures, never a statement's text: a period always
//! ends at the read just made, which brings the texts.

use dbine_driver::{TopStatement, TopStatements, TopStatementsOrder, WaitCategory};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// How long snapshots are kept.
pub const KEPT_FOR: i64 = 30 * DAY;

/// Servers that give their uptime in seconds move their start time a little
/// between reads.
const SAME_START: i64 = 10_000;

/// "Got worse": runs needed on each side, how many times slower or heavier,
/// and the least share of the period's time that matters.
const WORSE_RUNS: u64 = 5;
const WORSE_TIMES: f64 = 2.0;
const WORSE_SHARE: f64 = 0.01;

/// The totals of a statement or of one of its plans.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Counters {
    #[serde(rename = "n")]
    runs: u64,
    #[serde(rename = "t")]
    total_ms: f64,
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    cpu_ms: Option<f64>,
    #[serde(rename = "r", default, skip_serializing_if = "Option::is_none")]
    rows: Option<f64>,
    #[serde(rename = "l", default, skip_serializing_if = "Option::is_none")]
    logical_reads: Option<f64>,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    physical_reads: Option<f64>,
    #[serde(rename = "e", default, skip_serializing_if = "Option::is_none")]
    rows_examined: Option<f64>,
    /// By the engine's name of the wait.
    #[serde(rename = "w", default, skip_serializing_if = "HashMap::is_empty")]
    waits: HashMap<String, f64>,
    #[serde(rename = "p", default, skip_serializing_if = "HashMap::is_empty")]
    plans: HashMap<String, Counters>,
}

impl Counters {
    fn of(t: &TopStatement) -> Self {
        Self {
            runs: t.runs,
            total_ms: t.total_ms,
            cpu_ms: t.cpu_ms,
            rows: t.rows,
            logical_reads: t.logical_reads,
            physical_reads: t.physical_reads,
            rows_examined: t.rows_examined,
            waits: t.waits.iter().map(|w| (w.name.clone(), w.ms)).collect(),
            plans: t
                .plans
                .iter()
                .map(|p| {
                    let c = Counters {
                        runs: p.runs,
                        total_ms: p.total_ms,
                        logical_reads: p.logical_reads,
                        ..Default::default()
                    };
                    (p.id.clone(), c)
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Snapshot {
    at: i64,
    /// When the server started counting.
    since: Option<i64>,
    rows: HashMap<String, Counters>,
}

/// A connection's snapshots, oldest first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshots {
    list: Vec<Snapshot>,
}

/// A statement's key: the engine's id repeats across databases.
fn key(t: &TopStatement) -> String {
    format!("{}\u{1f}{}", t.id, t.database.as_deref().unwrap_or(""))
}

fn less(now: Option<f64>, then: Option<f64>) -> Option<f64> {
    now.map(|n| (n - then.unwrap_or(0.0)).max(0.0))
}

/// `now` with what `then` had taken off. The figures of one run (longest,
/// p95) belong to all the runs, so they go, unless there was nothing before.
fn subtract(now: &TopStatement, then: Option<&Counters>) -> Option<TopStatement> {
    let mut t = now.clone();
    // Fewer runs than before: the server forgot the statement in between and
    // counted it again from zero.
    let Some(then) = then.filter(|c| c.runs <= now.runs) else {
        return (t.runs > 0).then_some(t);
    };
    t.runs -= then.runs;
    if t.runs == 0 {
        return None;
    }
    t.total_ms = (t.total_ms - then.total_ms).max(0.0);
    t.max_ms = None;
    t.p95_ms = None;
    t.cpu_ms = less(t.cpu_ms, then.cpu_ms);
    t.rows = less(t.rows, then.rows);
    t.logical_reads = less(t.logical_reads, then.logical_reads);
    t.physical_reads = less(t.physical_reads, then.physical_reads);
    t.rows_examined = less(t.rows_examined, then.rows_examined);
    for w in &mut t.waits {
        w.ms = (w.ms - then.waits.get(&w.name).unwrap_or(&0.0)).max(0.0);
    }
    t.waits.retain(|w| w.ms > 0.0);
    t.waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    for p in &mut t.plans {
        if let Some(c) = then.plans.get(&p.id).filter(|c| c.runs <= p.runs) {
            p.runs -= c.runs;
            p.total_ms = (p.total_ms - c.total_ms).max(0.0);
            p.logical_reads = less(p.logical_reads, c.logical_reads);
        }
    }
    t.plans.retain(|p| p.runs > 0);
    t.plans.sort_by_key(|p| std::cmp::Reverse(p.runs));
    Some(t)
}

/// A period worked out from the snapshots, and the one just before it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Period {
    /// When it really starts: the snapshot it is measured from, which can be
    /// later than asked.
    pub from: i64,
    pub statements: Vec<TopStatement>,
    /// What the statements did before `from`, over the same length of time
    /// or since the oldest snapshot. Empty without one to measure from.
    pub before: Vec<TopStatement>,
}

impl Snapshots {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Adds a read of the whole server, ranked by total time, and forgets
    /// what is too old or too close together: all of the last two hours, one
    /// an hour for a day, one a day after that. `false`: not added, since
    /// the last one is under a minute old or there's nothing to keep.
    pub fn add(&mut self, top: &TopStatements) -> bool {
        let Some(at) = top.read_at.filter(|_| !top.statements.is_empty()) else {
            return false;
        };
        if self
            .list
            .last()
            .is_some_and(|s| (0..MINUTE).contains(&(at - s.at)))
        {
            return false;
        }
        // A clock set back: what is ahead of it can't be ordered.
        self.list.retain(|s| s.at < at && s.at >= at - KEPT_FOR);
        self.list.push(Snapshot {
            at,
            since: top.counters_since,
            rows: top
                .statements
                .iter()
                .map(|t| (key(t), Counters::of(t)))
                .collect(),
        });
        let mut slots = HashSet::new();
        // The oldest of each slot stays, so a period has where to start.
        self.list.retain(|s| {
            let age = at - s.at;
            let slot = match age {
                a if a <= 2 * HOUR => return true,
                a if a <= DAY => (0, s.at / HOUR),
                _ => (1, s.at / DAY),
            };
            slots.insert(slot)
        });
        true
    }

    /// The snapshots that count from the same start as `top`.
    fn comparable(&self, top: &TopStatements) -> Vec<&Snapshot> {
        let now = top.read_at.unwrap_or(i64::MAX);
        self.list
            .iter()
            .filter(|s| s.at < now)
            .filter(|s| match (s.since, top.counters_since) {
                (Some(a), Some(b)) => (a - b).abs() <= SAME_START,
                _ => true,
            })
            .collect()
    }

    /// What `top`'s statements did since `from`. `None` when there's no
    /// earlier snapshot to compare with.
    ///
    /// A statement that isn't in the earlier snapshot counts whole: it's
    /// new, or it was below the ones a snapshot keeps, so it had little.
    pub fn period(&self, top: &TopStatements, from: i64) -> Option<Period> {
        let list = self.comparable(top);
        let now = top.read_at?;
        let start = list
            .iter()
            .rev()
            .find(|s| s.at <= from)
            .or_else(|| list.first())?;
        let statements = top
            .statements
            .iter()
            .filter_map(|t| subtract(t, start.rows.get(&key(t))))
            .collect();
        let length = now - start.at;
        let earlier: Vec<_> = list.iter().filter(|s| s.at < start.at).collect();
        let base = earlier
            .iter()
            .rev()
            .find(|s| s.at <= start.at - length)
            .or_else(|| earlier.first());
        let before = base
            .map(|base| {
                top.statements
                    .iter()
                    .filter_map(|t| {
                        let k = key(t);
                        let then = start.rows.get(&k)?;
                        subtract(&as_statement(t, then), base.rows.get(&k))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Period {
            from: start.at,
            statements,
            before,
        })
    }
}

/// A snapshot's figures as the statement `t`.
fn as_statement(t: &TopStatement, c: &Counters) -> TopStatement {
    TopStatement {
        id: t.id.clone(),
        database: t.database.clone(),
        runs: c.runs,
        total_ms: c.total_ms,
        cpu_ms: c.cpu_ms,
        rows: c.rows,
        logical_reads: c.logical_reads,
        physical_reads: c.physical_reads,
        rows_examined: c.rows_examined,
        waits: c
            .waits
            .iter()
            .map(|(name, ms)| dbine_driver::StatementWait {
                category: WaitCategory::Other,
                name: name.clone(),
                ms: *ms,
            })
            .collect(),
        plans: c
            .plans
            .iter()
            .map(|(id, p)| dbine_driver::UsedPlan {
                id: id.clone(),
                runs: p.runs,
                total_ms: p.total_ms,
                logical_reads: p.logical_reads,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

/// How a statement compares with the period before.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Worse {
    /// Per run, before.
    pub mean_ms: f64,
    /// Logical reads or rows examined per run, before.
    pub reads: Option<f64>,
    /// The plan it runs with most is another one. Both things happened; one
    /// needn't be the cause of the other.
    pub plan_changed: bool,
}

fn mean(t: &TopStatement) -> f64 {
    t.total_ms / t.runs.max(1) as f64
}

fn reads(t: &TopStatement) -> Option<f64> {
    Some(t.logical_reads.or(t.rows_examined)? / t.runs.max(1) as f64)
}

fn main_plan(t: &TopStatement) -> Option<&str> {
    let p = t.plans.iter().max_by_key(|p| p.runs)?;
    Some(p.id.as_str())
}

/// The statements of `now` that got worse than in `before`, by position.
pub fn worse(now: &[TopStatement], before: &[TopStatement]) -> HashMap<usize, Worse> {
    let period: f64 = now.iter().map(|t| t.total_ms).sum();
    let before: HashMap<String, &TopStatement> = before.iter().map(|t| (key(t), t)).collect();
    let mut out = HashMap::new();
    for (i, t) in now.iter().enumerate() {
        let Some(b) = before.get(&key(t)) else {
            continue;
        };
        if t.runs < WORSE_RUNS || b.runs < WORSE_RUNS || t.total_ms < period * WORSE_SHARE {
            continue;
        }
        let slower = mean(b) > 0.0 && mean(t) >= mean(b) * WORSE_TIMES;
        let heavier =
            matches!((reads(t), reads(b)), (Some(n), Some(b)) if b > 0.0 && n >= b * WORSE_TIMES);
        if slower || heavier {
            out.insert(
                i,
                Worse {
                    mean_ms: mean(b),
                    reads: reads(b),
                    plan_changed: matches!((main_plan(t), main_plan(b)), (Some(n), Some(b)) if n != b),
                },
            );
        }
    }
    out
}

/// Ranks a period's statements as the engine would have, and keeps `limit`.
pub fn rank(list: &mut Vec<TopStatement>, order: TopStatementsOrder, limit: usize) {
    let by = |t: &TopStatement| match order {
        TopStatementsOrder::Total => t.total_ms,
        TopStatementsOrder::Mean => mean(t),
        TopStatementsOrder::Cpu => t.cpu_ms.unwrap_or(0.0),
        TopStatementsOrder::Reads => t.logical_reads.or(t.rows_examined).unwrap_or(0.0),
        TopStatementsOrder::Runs => t.runs as f64,
    };
    list.sort_by(|a, b| {
        by(b)
            .total_cmp(&by(a))
            .then(b.total_ms.total_cmp(&a.total_ms))
    });
    list.truncate(limit);
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{StatementWait, UsedPlan};

    const T0: i64 = 1_798_000_000_000;

    fn st(id: &str, runs: u64, total_ms: f64, reads: f64) -> TopStatement {
        TopStatement {
            id: id.into(),
            text: format!("SELECT {id}"),
            database: Some("v".into()),
            runs,
            total_ms,
            max_ms: Some(9.0),
            logical_reads: Some(reads),
            ..Default::default()
        }
    }

    fn top(at: i64, statements: Vec<TopStatement>) -> TopStatements {
        TopStatements {
            read_at: Some(at),
            counters_since: Some(T0 - DAY),
            statements,
            ..Default::default()
        }
    }

    fn plan(id: &str, runs: u64) -> UsedPlan {
        UsedPlan {
            id: id.into(),
            runs,
            ..Default::default()
        }
    }

    #[test]
    fn a_period_is_the_difference_between_two_reads() {
        let mut s = Snapshots::default();
        let mut a = st("a", 10, 100.0, 50.0);
        a.waits = vec![StatementWait {
            category: WaitCategory::Lock,
            name: "L".into(),
            ms: 5.0,
        }];
        s.add(&top(T0, vec![a.clone(), st("idle", 3, 3.0, 3.0)]));
        a = TopStatement {
            runs: 14,
            total_ms: 180.0,
            logical_reads: Some(90.0),
            ..a
        };
        a.waits[0].ms = 7.0;
        let now = top(
            T0 + HOUR,
            vec![a, st("idle", 3, 3.0, 3.0), st("new", 2, 8.0, 1.0)],
        );
        let p = s.period(&now, T0).unwrap();
        assert_eq!(p.from, T0);
        assert_eq!(p.statements.len(), 2, "what didn't run isn't listed");
        let a = &p.statements[0];
        assert_eq!((a.runs, a.total_ms, a.logical_reads), (4, 80.0, Some(40.0)));
        assert_eq!((a.max_ms, a.waits[0].ms), (None, 2.0));
        assert_eq!(a.waits[0].category, WaitCategory::Lock);
        assert_eq!(a.text, "SELECT a");
        assert_eq!(
            (p.statements[1].runs, p.statements[1].max_ms),
            (2, Some(9.0))
        );
        assert!(p.before.is_empty());
    }

    #[test]
    fn nothing_to_compare_with_is_no_period() {
        let s = Snapshots::default();
        assert_eq!(s.period(&top(T0, vec![]), T0 - HOUR), None);
        // The server was restarted since the snapshot.
        let mut s = Snapshots::default();
        s.add(&top(T0, vec![st("a", 10, 1.0, 1.0)]));
        let mut now = top(T0 + HOUR, vec![st("a", 2, 1.0, 1.0)]);
        now.counters_since = Some(T0 + MINUTE);
        assert_eq!(s.period(&now, T0), None);
        // Its start moves by a second between reads: the same one.
        now.counters_since = Some(T0 - DAY + 1000);
        assert!(s.period(&now, T0).is_some());
    }

    #[test]
    fn a_statement_the_server_forgot_counts_from_zero() {
        let mut s = Snapshots::default();
        s.add(&top(T0, vec![st("a", 100, 900.0, 9.0)]));
        let p = s
            .period(&top(T0 + HOUR, vec![st("a", 7, 70.0, 7.0)]), T0)
            .unwrap();
        assert_eq!((p.statements[0].runs, p.statements[0].total_ms), (7, 70.0));
    }

    #[test]
    fn it_starts_at_the_oldest_snapshot_when_there_is_no_older_one() {
        let mut s = Snapshots::default();
        s.add(&top(T0, vec![st("a", 1, 1.0, 1.0)]));
        s.add(&top(T0 + 5 * MINUTE, vec![st("a", 2, 2.0, 2.0)]));
        let now = top(T0 + 10 * MINUTE, vec![st("a", 5, 5.0, 5.0)]);
        assert_eq!(s.period(&now, T0 - DAY).unwrap().from, T0);
        assert_eq!(
            s.period(&now, T0 + 6 * MINUTE).unwrap().statements[0].runs,
            3
        );
    }

    #[test]
    fn worse_needs_runs_times_and_share() {
        let before = vec![
            st("slow", 10, 100.0, 100.0),
            st("reads", 10, 100.0, 100.0),
            st("same", 10, 100.0, 100.0),
            st("few", 4, 4.0, 4.0),
            st("trifle", 10, 0.1, 1.0),
        ];
        let now = vec![
            st("slow", 10, 200.0, 100.0),
            st("reads", 10, 110.0, 250.0),
            st("same", 20, 390.0, 390.0),
            st("few", 10, 100.0, 4.0),
            st("trifle", 10, 1.0, 1.0),
            st("new", 10, 500.0, 1.0),
        ];
        let w = worse(&now, &before);
        let mut which: Vec<_> = w.keys().copied().collect();
        which.sort_unstable();
        assert_eq!(which, [0, 1]);
        assert_eq!((w[&0].mean_ms, w[&0].reads), (10.0, Some(10.0)));
        assert!(!w[&0].plan_changed);
    }

    #[test]
    fn worse_with_another_plan_is_told_from_the_snapshots() {
        let with = |at, runs, ms, plans| {
            let mut t = st("a", runs, ms, 1.0);
            t.plans = plans;
            top(at, vec![t])
        };
        let mut s = Snapshots::default();
        s.add(&with(T0, 10, 10.0, vec![plan("p", 10)]));
        s.add(&with(T0 + HOUR, 30, 30.0, vec![plan("p", 30)]));
        let now = with(T0 + 2 * HOUR, 50, 230.0, vec![plan("p", 32), plan("q", 18)]);
        let p = s.period(&now, T0 + HOUR).unwrap();
        assert_eq!((p.statements[0].runs, p.before[0].runs), (20, 20));
        assert_eq!(p.statements[0].plans[0].id, "q");
        let w = worse(&p.statements, &p.before);
        assert!(w[&0].plan_changed);
        assert_eq!(w[&0].mean_ms, 1.0);
    }

    #[test]
    fn old_snapshots_thin_out_and_go() {
        let mut s = Snapshots::default();
        let mut at = T0;
        while at <= T0 + 40 * DAY {
            assert!(s.add(&top(at, vec![st("a", 1, 1.0, 1.0)])));
            at += 5 * MINUTE;
        }
        let last = s.list.last().unwrap().at;
        assert!(s.list.len() < 90, "{}", s.list.len());
        assert!(s.list[0].at >= last - KEPT_FOR && s.list[0].at < last - 28 * DAY);
        assert_eq!(s.list.iter().filter(|x| x.at >= last - HOUR).count(), 13);
        assert!(s.list.windows(2).all(|w| w[0].at < w[1].at));
        // Refreshing by hand doesn't pile them up.
        assert!(!s.add(&top(last + 1000, vec![st("a", 1, 1.0, 1.0)])));
        assert!(!s.add(&top(last + HOUR, vec![])));
    }

    #[test]
    fn what_is_kept_has_no_sql() {
        let mut s = Snapshots::default();
        s.add(&top(T0, vec![st("a", 1, 1.5, 1.0)]));
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("SELECT"), "{json}");
        assert_eq!(serde_json::from_str::<Snapshots>(&json).unwrap(), s);
    }

    #[test]
    fn ranks_by_what_was_asked() {
        let mut l = vec![st("a", 1, 9.0, 1.0), st("b", 9, 1.0, 5.0)];
        rank(&mut l, TopStatementsOrder::Reads, 1);
        assert_eq!(l[0].id, "b");
        assert_eq!(l.len(), 1);
    }
}
