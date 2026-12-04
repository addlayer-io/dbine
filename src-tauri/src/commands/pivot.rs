//! The pivot table over the whole result of its query (the results grid's
//! and the notebook cell's "Tabla dinámica"), not just the rows they
//! fetched. The answer is the raw groups by every pivot field (row fields,
//! then column fields) with their measures; the UI shapes them into the
//! table, its totals and its "Otros" column (`web/src/composables/pivot.ts`).
//!
//! The fields map onto an [`AggregateSpec`]: key 0 is `x`, key 1 `split`,
//! the rest `more`. Then, as the charts over the whole result
//! (`commands::chart`):
//!
//! - where the driver builds a `GROUP BY` (`Driver::aggregate_query`) and
//!   the server runs it, only the groups come back;
//! - else the query runs again and its rows stream through an `Aggregator`,
//!   up to [`CLIENT_ROW_CAP`] rows;
//! - a notebook's DataFrame SQL cell groups on its tab's DuckDB session
//!   (`notebook_tab`, see `notebook::local::pivot_local`).
//!
//! A driver host published before `AggregateSpec::more` ignores it and
//! clamps `max_groups` to [`LEGACY_MAX_GROUPS`]: [`server_plan`] spots it
//! and falls back to the client path (more than two fields) or reads its
//! cut for what it is (10,000 groups).
//!
//! Reads only, on a read-only session of its own (`pivot:<pivot_id>`, which
//! `cancel_query` stops). Not offered to MCP or the AI assistant.

use crate::commands::chart::{client_read, query_units, read, Fail, Stop, CLIENT_ROW_CAP};
use crate::commands::schema::driver_of;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_driver::aggregate::{
    self, groups_from_grouped, AggregateMethod, AggregateSpec, ChartKind, GroupStats, Grouped,
    Measure,
};
use dbine_driver::{Driver, Language, Session};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::State;

/// What hosts published before [`AggregateSpec::more`] clamp `max_groups`
/// to.
pub const LEGACY_MAX_GROUPS: u32 = 10_000;

#[derive(Deserialize)]
pub struct PivotArgs {
    /// Names this run's session (`pivot:<pivot_id>`): `cancel_query` with
    /// that id stops it.
    pub pivot_id: String,
    #[serde(default)]
    pub connection_id: String,
    #[serde(default)]
    pub database: String,
    /// A DataFrame SQL cell's pivot: the notebook tab whose DuckDB session
    /// (`nbx:<tab>`) groups it, instead of a connection.
    #[serde(default)]
    pub notebook_tab: Option<String>,
    /// The query the pivot reads (the cell's or the editor's).
    pub query: String,
    /// Row fields, then column fields.
    pub keys: Vec<String>,
    pub measures: Vec<Measure>,
}

/// The pivot's groups over the whole result.
#[derive(Debug, Serialize)]
pub struct PivotGroups {
    /// Sorted by their keys on the client path; in the server's order
    /// otherwise (the UI sorts them).
    pub groups: Vec<GroupStats>,
    pub method: AggregateMethod,
    /// Rows the groups cover, when known (not when groups were cut on the
    /// server).
    pub rows_scanned: Option<u64>,
    /// The client path stopped at its row cap: the groups cover the first
    /// rows.
    pub rows_capped: bool,
    /// More groups than asked for: the last ones (in key order) were left
    /// out.
    pub groups_truncated: bool,
    /// The client path kept at most `GROUPS_IN_MEMORY` (200,000) groups and
    /// left out the rows of later ones, wherever they fall: any cell may be
    /// missing, so the UI shows no totals.
    pub groups_dropped: bool,
}

/// The spec for the pivot's fields (`keys`: row fields, then column
/// fields) and measures: keys 0, 1 and 2… go to `x`, `split` and `more`,
/// with [`aggregate::MAX_GROUPS`] groups.
pub fn pivot_spec(keys: &[String], measures: &[Measure]) -> CommandResult<AggregateSpec> {
    if measures.is_empty() {
        return Err(CommandError::BadRequest(
            "elegí al menos un valor para la tabla dinámica".into(),
        ));
    }
    if let Some(k) = keys
        .iter()
        .enumerate()
        .find_map(|(i, k)| keys[..i].contains(k).then_some(k))
    {
        return Err(CommandError::BadRequest(format!(
            "«{k}» está dos veces entre filas y columnas"
        )));
    }
    let spec = AggregateSpec {
        x: keys.first().cloned(),
        split: keys.get(1).cloned(),
        more: keys.iter().skip(2).cloned().collect(),
        measures: measures.to_vec(),
        max_groups: aggregate::MAX_GROUPS,
    };
    aggregate::validate(&spec).map_err(|e| CommandError::BadRequest(e.to_string()))
}

/// The grouped statement for `spec` and the most groups it gives, or `None`
/// to read the rows instead. This is the probe for driver hosts published
/// before `AggregateSpec::more` (a plugin host, an Enterprise Bastion):
/// they ignore `more` and clamp `max_groups` to [`LEGACY_MAX_GROUPS`].
/// Every call only builds text (nothing runs on the server):
///
/// - the driver builds nothing: `None`;
/// - with extra keys, the same statement as without them: an older host,
///   whose `GROUP BY` has two keys: `None` (its numbers would be wrong);
/// - the same statement as with [`LEGACY_MAX_GROUPS`]: the limit is that.
fn server_plan(
    build: impl Fn(&AggregateSpec) -> dbine_driver::Result<String>,
    spec: &AggregateSpec,
) -> Option<(String, u32)> {
    let sql = build(spec).ok()?;
    let same = |other: &AggregateSpec| build(other).is_ok_and(|s| s == sql);
    if !spec.more.is_empty() {
        let fewer = AggregateSpec {
            more: Vec::new(),
            ..spec.clone()
        };
        if same(&fewer) {
            return None;
        }
    }
    let legacy = AggregateSpec {
        max_groups: LEGACY_MAX_GROUPS,
        ..spec.clone()
    };
    let limit = if same(&legacy) {
        spec.max_groups.min(LEGACY_MAX_GROUPS)
    } else {
        spec.max_groups
    };
    Some((sql, limit))
}

/// The pivot's groups on `s` (a read-only session): the server's
/// `GROUP BY` where the driver builds one and the server runs it, else the
/// client path over at most `cap` rows.
pub(crate) async fn pivot_on(
    driver: &dyn Driver,
    s: &mut dyn Session,
    query: &str,
    spec: &AggregateSpec,
    cap: u64,
    stop: &Stop<'_>,
) -> CommandResult<PivotGroups> {
    let query = query.trim();
    if query.is_empty() {
        return Err(CommandError::BadRequest(
            "no hay consulta para la tabla dinámica".into(),
        ));
    }
    let language = driver.info().language;
    if matches!(language, Language::Sql | Language::Cql) && query_units(driver, query).len() > 1 {
        return Err(CommandError::BadRequest(
            "la tabla dinámica sobre todo el resultado lee una sola consulta: dejá solo esa consulta"
                .into(),
        ));
    }
    let spec = aggregate::validate(spec).map_err(|e| CommandError::BadRequest(e.to_string()))?;
    if let Some((statement, limit)) = server_plan(|x| driver.aggregate_query(query, x), &spec) {
        let max = limit as usize;
        match read(driver, s, query, &statement, max + 1, None, None, stop).await {
            Ok((out, _)) => {
                let rows = out
                    .results
                    .iter()
                    .find(|r| !r.columns.is_empty())
                    .map(|r| r.rows.as_slice())
                    .unwrap_or_default();
                match groups_from_grouped(&spec, rows) {
                    Ok(mut groups) => {
                        let truncated = groups.len() > max;
                        groups.truncate(max);
                        let rows_scanned = (!truncated).then(|| groups.iter().map(|g| g.n).sum());
                        return Ok(PivotGroups {
                            groups,
                            method: AggregateMethod::Server,
                            rows_scanned,
                            rows_capped: false,
                            groups_truncated: truncated,
                            groups_dropped: false,
                        });
                    }
                    Err(e) => {
                        tracing::debug!(%e, "pivot: the grouped rows don't read; grouping in DBine");
                    }
                }
            }
            Err(Fail::Failed(e)) => {
                // The query wrapped in a GROUP BY isn't valid there: the
                // rows are read instead.
                tracing::debug!(%e, "pivot: the grouped statement failed; grouping in DBine");
            }
            Err(f) => return Err(f.into()),
        }
    }
    let agg = client_read(driver, s, query, &ChartKind::Group(spec.clone()), cap, stop).await?;
    let g = agg
        .lock()
        .map_err(|_| CommandError::Internal("agregador de la tabla dinámica".into()))?
        .finish_groups()?;
    Ok(client_groups(g, spec.max_groups as usize))
}

/// The client path's groups (sorted by their keys) as the answer: cut to
/// `max` at the end; groups dropped past the memory cap are said apart, as
/// they can be anywhere.
fn client_groups(g: Grouped, max: usize) -> PivotGroups {
    let truncated = g.groups.len() > max;
    let mut groups = g.groups;
    groups.truncate(max);
    PivotGroups {
        groups,
        method: AggregateMethod::Client,
        rows_scanned: Some(g.rows_scanned),
        rows_capped: g.rows_capped,
        groups_truncated: truncated,
        groups_dropped: g.groups_dropped,
    }
}

/// The pivot's groups over the whole result of `query`.
#[tauri::command(rename_all = "camelCase")]
pub async fn pivot_aggregate(
    state: State<'_, AppState>,
    args: PivotArgs,
) -> CommandResult<PivotGroups> {
    let spec = pivot_spec(&args.keys, &args.measures)?;
    if let Some(tab) = args.notebook_tab.as_deref().filter(|t| !t.is_empty()) {
        return crate::notebook::local::pivot_local(&state, tab, &args.query, &spec).await;
    }
    let driver = driver_of(&state, &args.connection_id)?;
    let key = format!("pivot:{}", args.pivot_id);
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let result = {
        let mut s = entry.session.lock().await;
        let stop = Stop {
            cancel: &entry.cancel,
            cancelled: &entry.cancelled,
            interrupter: entry.interrupter.as_ref(),
        };
        pivot_on(
            driver.as_ref(),
            &mut **s,
            &args.query,
            &spec,
            CLIENT_ROW_CAP,
            &stop,
        )
        .await
    };
    // The session was only for this pivot (and a stopped statement leaves
    // it in an unknown state).
    state
        .sessions
        .remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::AggFn;

    #[test]
    fn pivot_spec_maps_keys_onto_x_split_and_more() {
        let k = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let count = vec![Measure {
            column: None,
            func: AggFn::Count,
        }];
        let s = pivot_spec(&k(&["a", "b", "c", "d"]), &count).unwrap();
        assert_eq!(
            (
                s.x.as_deref(),
                s.split.as_deref(),
                s.more.clone(),
                s.max_groups
            ),
            (Some("a"), Some("b"), k(&["c", "d"]), aggregate::MAX_GROUPS)
        );
        let one = pivot_spec(&k(&["a"]), &count).unwrap();
        assert_eq!(
            (one.x.as_deref(), one.split, one.more.len()),
            (Some("a"), None, 0)
        );
        assert!(pivot_spec(&[], &count).unwrap().x.is_none());
        assert!(pivot_spec(&k(&["a", "a"]), &count).is_err());
        assert!(pivot_spec(&k(&["a"]), &[]).is_err());
    }

    #[test]
    fn groups_dropped_on_the_client_are_reported_apart_from_a_cut() {
        let g = |k: &str| GroupStats {
            keys: vec![Some(k.into())],
            n: 1,
            values: vec![Some(1.0)],
            numbers: vec![1],
        };
        let grouped = |dropped| aggregate::Grouped {
            groups: vec![g("a"), g("b"), g("c")],
            rows_scanned: 5,
            rows_capped: false,
            groups_dropped: dropped,
        };
        let cut = client_groups(grouped(false), 2);
        assert_eq!(
            (cut.groups.len(), cut.groups_truncated, cut.groups_dropped),
            (2, true, false)
        );
        let dropped = client_groups(grouped(true), 10);
        assert_eq!(
            (
                dropped.groups.len(),
                dropped.groups_truncated,
                dropped.groups_dropped
            ),
            (3, false, true)
        );
        assert_eq!(dropped.rows_scanned, Some(5));
    }

    #[test]
    fn server_plan_spots_older_hosts() {
        use dbine_driver::aggregate::{grouped_sql, SqlShape};
        let new = |s: &AggregateSpec| grouped_sql(&SqlShape::ansi(), "SELECT * FROM t", s);
        // A host published before `more`: ignores it, clamps max_groups to 10,000.
        let old = |s: &AggregateSpec| {
            let mut o = s.clone();
            o.more.clear();
            o.max_groups = o.max_groups.min(LEGACY_MAX_GROUPS);
            grouped_sql(&SqlShape::ansi(), "SELECT * FROM t", &o)
        };
        let none = |_: &AggregateSpec| Err(dbine_driver::Error::Unsupported("x".into()));
        let count = vec![Measure {
            column: None,
            func: AggFn::Count,
        }];
        let three = pivot_spec(&["r".into(), "c".into(), "k".into()], &count).unwrap();
        let two = pivot_spec(&["r".into(), "c".into()], &count).unwrap();
        assert_eq!(
            server_plan(new, &three).map(|p| p.1),
            Some(aggregate::MAX_GROUPS)
        );
        assert_eq!(server_plan(old, &three), None); // would group by two keys: client path
        let (sql, limit) = server_plan(old, &two).unwrap();
        assert_eq!(limit, LEGACY_MAX_GROUPS);
        assert!(sql.ends_with("LIMIT 10001"));
        assert_eq!(server_plan(none, &two), None);
        // A small max_groups stays itself, whatever the host.
        let few = AggregateSpec {
            max_groups: 3,
            ..two.clone()
        };
        assert_eq!(server_plan(old, &few).map(|p| p.1), Some(3));
    }
}
