//! "Consultas costosas" ([`crate::Session::top_statements`]): the statements
//! that cost the server the most, from the statistics the engine keeps on
//! its own (Query Store, V$SQLSTATS, pg_stat_statements, the digest
//! summary…).
//!
//! Every call here is a read: a driver never turns on a feature, an
//! extension or a setting to have more to show. What is missing goes in
//! [`TopStatements::notes`]. A figure the engine doesn't report is `None`,
//! never a zero.
//!
//! Instants are milliseconds since the Unix epoch, in UTC.

use crate::model::Plan;
use serde::{Deserialize, Serialize};

/// What an engine can tell about its past statements
/// (`Capabilities::top_statements`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopStatementsSupport {
    /// It keeps figures by period, so `from` and `to` are honoured. Without
    /// it they are totals since [`TopStatements::since`], and DBine compares
    /// snapshots.
    #[serde(default)]
    pub window: bool,
    /// Waits per statement.
    #[serde(default)]
    pub waits: bool,
    /// [`crate::Session::statement_plan`] gives a plan.
    #[serde(default)]
    pub plans: bool,
    /// [`crate::Session::plan_force_script`] gives a script.
    #[serde(default)]
    pub force_plan: bool,
}

/// What the statements are ranked by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TopStatementsOrder {
    #[default]
    Total,
    Mean,
    Cpu,
    Reads,
    Runs,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TopStatementsOptions {
    /// Period, when the engine keeps one ([`TopStatementsSupport::window`]).
    #[serde(default)]
    pub from: Option<i64>,
    #[serde(default)]
    pub to: Option<i64>,
    /// Only this database's statements. `None`: all the engine shows, or the
    /// session's database where the statistics are per database.
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub order_by: TopStatementsOrder,
    /// See [`TopStatementsOptions::limit`].
    #[serde(default)]
    pub limit: u32,
}

impl TopStatementsOptions {
    pub const DEFAULT_LIMIT: u32 = 100;
    pub const MAX_LIMIT: u32 = 500;

    /// How many statements to read: 100 unless asked, 500 at most.
    pub fn limit(&self) -> u32 {
        match self.limit {
            0 => Self::DEFAULT_LIMIT,
            n => n.min(Self::MAX_LIMIT),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TopStatements {
    /// Where it comes from, in the engine's words ("Query Store",
    /// "pg_stat_statements", "V$SQLSTATS"…).
    pub source: String,
    /// What this read has, which can be less than the driver's capability:
    /// without Query Store, SQL Server has no periods.
    #[serde(default)]
    pub support: TopStatementsSupport,
    /// The oldest moment the figures cover, when the engine says it.
    #[serde(default)]
    pub since: Option<i64>,
    /// The server's clock when it was read.
    #[serde(default)]
    pub read_at: Option<i64>,
    /// When the counters were last reset: a snapshot taken before it can't
    /// be compared with this one.
    #[serde(default)]
    pub counters_since: Option<i64>,
    pub statements: Vec<TopStatement>,
    /// What couldn't be read and why (a missing permission or extension).
    #[serde(default)]
    pub notes: Vec<String>,
}

/// A statement, its values aside, and what its runs added up to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TopStatement {
    /// The engine's own id, the same between reads (query_id, sql_id,
    /// queryid, digest).
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub database: Option<String>,
    pub runs: u64,
    pub total_ms: f64,
    #[serde(default)]
    pub max_ms: Option<f64>,
    #[serde(default)]
    pub p95_ms: Option<f64>,
    /// These are totals of all the runs, like `total_ms`.
    #[serde(default)]
    pub cpu_ms: Option<f64>,
    #[serde(default)]
    pub rows: Option<f64>,
    /// Pages, blocks or buffers, whichever the engine counts.
    #[serde(default)]
    pub logical_reads: Option<f64>,
    #[serde(default)]
    pub physical_reads: Option<f64>,
    /// Rows or documents read to answer, where the engine counts those
    /// instead of pages.
    #[serde(default)]
    pub rows_examined: Option<f64>,
    #[serde(default)]
    pub last_run: Option<i64>,
    /// Longest first.
    #[serde(default)]
    pub waits: Vec<StatementWait>,
    /// Most used first.
    #[serde(default)]
    pub plans: Vec<UsedPlan>,
}

/// DBine's own short list, so every engine reads alike.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitCategory {
    Cpu,
    Disk,
    Lock,
    Memory,
    Parallelism,
    Network,
    Log,
    /// Also what a newer host sends and this app doesn't know.
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatementWait {
    pub category: WaitCategory,
    /// The engine's name for it, for the tooltip.
    pub name: String,
    pub ms: f64,
}

/// A plan the statement ran with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsedPlan {
    pub id: String,
    pub runs: u64,
    pub total_ms: f64,
    #[serde(default)]
    pub logical_reads: Option<f64>,
    #[serde(default)]
    pub last_used: Option<i64>,
    #[serde(default)]
    pub forced: bool,
}

/// Which plan of which statement.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatementPlanRef {
    /// [`TopStatement::id`] and [`TopStatement::database`].
    pub statement: String,
    #[serde(default)]
    pub database: Option<String>,
    /// [`UsedPlan::id`]. `None` where the engine keeps no plans: one is
    /// estimated now.
    #[serde(default)]
    pub plan: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatementPlan {
    pub plan: Plan,
    /// The values the plan was compiled for.
    #[serde(default)]
    pub compiled_params: Vec<CompiledParam>,
    /// The engine kept no plan: this is what it would use now.
    #[serde(default)]
    pub estimated_now: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompiledParam {
    pub name: String,
    #[serde(default)]
    pub data_type: Option<String>,
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_has_a_default_and_a_ceiling() {
        let with = |limit| TopStatementsOptions {
            limit,
            ..Default::default()
        };
        assert_eq!(with(0).limit(), 100);
        assert_eq!(with(7).limit(), 7);
        assert_eq!(with(90_000).limit(), 500);
    }

    #[test]
    fn an_unknown_wait_category_is_other() {
        let w: StatementWait =
            serde_json::from_str(r#"{"category":"quantum","name":"q","ms":1.0}"#).unwrap();
        assert_eq!(w.category, WaitCategory::Other);
        let w: StatementWait =
            serde_json::from_str(r#"{"category":"lock","name":"LCK_M_X","ms":1.0}"#).unwrap();
        assert_eq!(w.category, WaitCategory::Lock);
    }
}
