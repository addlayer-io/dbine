//! "Consultas costosas": what the driver reports, as a period and compared
//! with the one before.
//!
//! An engine that keeps figures by period (Query Store) is asked for both.
//! For the rest, DBine keeps snapshots of the counters per connection
//! ([`dbine_core::top_statements`]) in the encrypted store; without a vault
//! they stay in memory.

use crate::error::{CommandError, CommandResult};
use crate::sealed_store::{self, Item, Slot};
use crate::state::{AppState, SessionEntry};
use dbine_core::catalog_reads::only_catalog;
use dbine_core::top_statements::{rank, worse, Snapshots, Worse};
use dbine_driver::{
    Driver, Error, Language, StatementPlan, StatementPlanRef, TopStatement, TopStatements,
    TopStatementsOptions, TopStatementsOrder, TopStatementsSupport,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::State;

/// Every connection's snapshots read so far.
static KEPT: Mutex<Option<HashMap<String, Snapshots>>> = Mutex::new(None);

fn item(connection_id: &str) -> Option<Item> {
    Item::new(Slot::TopStatements, Some(connection_id.to_string())).ok()
}

fn with_kept<T>(f: impl FnOnce(&mut HashMap<String, Snapshots>) -> T) -> T {
    let mut g = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// Goes up with each purge: a read that began before one keeps nothing, so
/// what was deleted doesn't come back.
static FORGOTTEN: AtomicU64 = AtomicU64::new(0);

/// A connection's snapshots, gone.
pub(crate) fn forget(connection_id: &str) {
    with_kept(|k| {
        FORGOTTEN.fetch_add(1, Ordering::SeqCst);
        k.remove(connection_id);
        if let Some(i) = item(connection_id) {
            sealed_store::delete(&i);
        }
    });
}

/// The snapshots of every Enterprise connection, gone.
pub(crate) fn forget_company() {
    let prefix = dbine_core::purge::COMPANY_PREFIX;
    with_kept(|k| {
        FORGOTTEN.fetch_add(1, Ordering::SeqCst);
        k.retain(|id, _| !id.starts_with(prefix));
        sealed_store::delete_prefix(Slot::TopStatements, prefix);
    });
}

/// The period since `from` out of `top`, by the snapshots kept, and `top`
/// added to them. The flag says whether they are on disk.
fn compare(
    connection_id: &str,
    top: &TopStatements,
    from: Option<i64>,
    forgotten: u64,
) -> (Option<dbine_core::top_statements::Period>, bool) {
    // The lock is held all along: a purge waits, and then removes the file.
    with_kept(|k| {
        if FORGOTTEN.load(Ordering::SeqCst) != forgotten {
            return (None, true);
        }
        let item = item(connection_id);
        let list = k.entry(connection_id.to_string()).or_insert_with(|| {
            item.as_ref()
                .and_then(|i| sealed_store::get(i).value)
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default()
        });
        let period = from.and_then(|from| list.period(top, from));
        let mut saved = true;
        if list.add(top) {
            saved = match (&item, serde_json::to_string(&*list)) {
                (Some(i), Ok(json)) => sealed_store::set(i, &json).unwrap_or_else(|e| {
                    tracing::warn!("top statements' snapshots not saved: {e}");
                    false
                }),
                _ => false,
            };
        }
        (period, saved)
    })
}

#[derive(Deserialize)]
pub struct TopArgs {
    pub connection_id: String,
    /// `None`: the whole server.
    #[serde(default)]
    pub database: Option<String>,
    /// The last so many milliseconds. `None`: all the server has.
    #[serde(default)]
    pub period_ms: Option<i64>,
    #[serde(default)]
    pub order_by: TopStatementsOrder,
    /// Leave out the statements that only read the server's catalog: DBine's
    /// own, and other tools'.
    #[serde(default)]
    pub hide_catalog: bool,
}

#[derive(Serialize)]
pub struct TopItem {
    #[serde(flatten)]
    pub statement: TopStatement,
    /// It got worse than in the period before.
    pub worse: Option<Worse>,
}

#[derive(Serialize)]
pub struct TopView {
    pub source: String,
    pub support: TopStatementsSupport,
    pub notes: Vec<String>,
    /// What the figures cover, as far as it's known.
    pub from: Option<i64>,
    pub to: Option<i64>,
    /// A period was asked and there's no earlier snapshot yet: these are the
    /// server's totals.
    pub totals: bool,
    /// There was a period before to compare with.
    pub compared: bool,
    /// Snapshots are kept on this machine, not only in memory.
    pub saved: bool,
    /// How many statements left out only read the server's catalog.
    pub hidden: usize,
    pub statements: Vec<TopItem>,
}

/// A session of its own, on the database asked: some engines only show the
/// statements, or plan them, from inside it.
async fn entry(
    state: &AppState,
    connection_id: &str,
    database: Option<&str>,
) -> CommandResult<(String, Arc<SessionEntry>)> {
    let key = format!("top:{connection_id}");
    let entry = state
        .session(&key, connection_id, database.unwrap_or(""))
        .await?;
    Ok((key, entry))
}

/// A dropped connection would fail every read: reconnect next time.
fn checked<T>(state: &AppState, key: &str, r: dbine_driver::Result<T>) -> CommandResult<T> {
    if matches!(
        r,
        Err(Error::Connect(_) | Error::ConnectFailed(_) | Error::Io(_))
    ) {
        state.sessions.remove(key);
    }
    Ok(r?)
}

fn view(top: TopStatements, statements: Vec<TopStatement>, before: &[TopStatement]) -> TopView {
    let mut marks = worse(&statements, before);
    TopView {
        source: top.source,
        support: top.support,
        notes: top.notes,
        from: top.since,
        to: top.read_at,
        totals: false,
        compared: !before.is_empty(),
        saved: true,
        hidden: 0,
        statements: statements
            .into_iter()
            .enumerate()
            .map(|(i, statement)| TopItem {
                statement,
                worse: marks.remove(&i),
            })
            .collect(),
    }
}

/// Takes out the statements that only read the catalog, and says how many.
fn without_catalog(list: &mut Vec<TopStatement>, d: &dyn Driver) -> usize {
    let info = d.info();
    if info.language != Language::Sql {
        return 0;
    }
    let (all, dialect) = (list.len(), d.script_dialect());
    list.retain(|t| !only_catalog(&t.text, info.dialect, &dialect));
    all - list.len()
}

#[tauri::command(rename_all = "camelCase")]
pub async fn top_statements(state: State<'_, AppState>, args: TopArgs) -> CommandResult<TopView> {
    let database = args.database.filter(|d| !d.is_empty());
    let forgotten = FORGOTTEN.load(Ordering::SeqCst);
    let (key, entry) = entry(&state, &args.connection_id, database.as_deref()).await?;
    let driver = super::schema::driver_of(&state, &args.connection_id).ok();
    let mut session = entry.session.lock().await;
    let now = chrono::Utc::now().timestamp_millis();
    let period = args.period_ms.filter(|p| *p > 0);
    let opts = TopStatementsOptions {
        from: period.map(|p| now - p),
        to: None,
        database: database.clone(),
        order_by: args.order_by,
        // Those left out would take the place of others.
        limit: if args.hide_catalog {
            TopStatementsOptions::MAX_LIMIT
        } else {
            0
        },
    };
    let limit = TopStatementsOptions::DEFAULT_LIMIT as usize;
    let hide = |list: &mut Vec<TopStatement>| match &driver {
        Some(d) if args.hide_catalog => without_catalog(list, d.as_ref()),
        _ => 0,
    };
    let mut top = checked(&state, &key, session.top_statements(&opts).await)?;
    let hidden = hide(&mut top.statements);
    top.statements.truncate(limit);
    if top.support.window {
        let before = match (period, top.since) {
            (Some(p), Some(since)) if since < now - p => {
                let opts = TopStatementsOptions {
                    from: Some(now - 2 * p),
                    to: opts.from,
                    limit: TopStatementsOptions::MAX_LIMIT,
                    ..opts
                };
                checked(&state, &key, session.top_statements(&opts).await)?.statements
            }
            _ => Vec::new(),
        };
        let from = top.since.max(period.map(|p| now - p));
        let statements = top.statements.clone();
        return Ok(TopView {
            from,
            hidden,
            ..view(top, statements, &before)
        });
    }
    // Snapshots are of the whole server and by total time, whatever is on
    // screen, so any two can be compared.
    let opts = TopStatementsOptions {
        limit: TopStatementsOptions::MAX_LIMIT,
        ..Default::default()
    };
    let whole = checked(&state, &key, session.top_statements(&opts).await)?;
    drop(session);
    let id = args.connection_id.clone();
    let (whole, (found, saved)) = tokio::task::spawn_blocking(move || {
        let r = compare(&id, &whole, period.map(|p| now - p), forgotten);
        (whole, r)
    })
    .await
    .map_err(|e| CommandError::Internal(e.to_string()))?;
    let here = |t: &TopStatement| match (&database, &t.database) {
        (Some(d), Some(of)) => d == of,
        (Some(_), None) => false,
        (None, _) => true,
    };
    // What only the read on screen says: why it's this source.
    let notes = top.notes.clone();
    let mut out = match (period, found) {
        (Some(_), Some(p)) => {
            let mut statements: Vec<_> = p.statements.into_iter().filter(here).collect();
            let hidden = hide(&mut statements);
            rank(&mut statements, args.order_by, limit);
            TopView {
                from: Some(p.from),
                hidden,
                ..view(whole, statements, &p.before)
            }
        }
        (asked, _) => {
            let statements = top.statements.clone();
            TopView {
                totals: asked.is_some(),
                hidden,
                ..view(top, statements, &[])
            }
        }
    };
    out.notes = notes;
    out.saved = saved;
    Ok(out)
}

#[derive(Deserialize)]
pub struct PlanArgs {
    pub connection_id: String,
    pub which: StatementPlanRef,
}

/// The plan a statement used, or the one the engine would use now.
#[tauri::command(rename_all = "camelCase")]
pub async fn top_statement_plan(
    state: State<'_, AppState>,
    args: PlanArgs,
) -> CommandResult<StatementPlan> {
    let (key, entry) = entry(&state, &args.connection_id, args.which.database.as_deref()).await?;
    let result = entry.session.lock().await.statement_plan(&args.which).await;
    checked(&state, &key, result)
}

#[derive(Deserialize)]
pub struct ScriptArgs {
    pub connection_id: String,
    pub which: StatementPlanRef,
    /// `false`: the script that lets go of it.
    pub force: bool,
}

/// The script that makes the engine keep to a plan. It's opened in the
/// editor; nothing here runs it.
#[tauri::command(rename_all = "camelCase")]
pub async fn top_statement_script(
    state: State<'_, AppState>,
    args: ScriptArgs,
) -> CommandResult<String> {
    let (key, entry) = entry(&state, &args.connection_id, args.which.database.as_deref()).await?;
    let result = entry
        .session
        .lock()
        .await
        .plan_force_script(&args.which, args.force)
        .await;
    checked(&state, &key, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The purges' count is the process's, so these tests take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn compare(
        id: &str,
        t: &TopStatements,
        from: Option<i64>,
    ) -> (Option<dbine_core::top_statements::Period>, bool) {
        super::compare(id, t, from, FORGOTTEN.load(Ordering::SeqCst))
    }

    #[test]
    fn a_read_that_began_before_a_purge_keeps_nothing() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let id = "test-top-late";
        let before = FORGOTTEN.load(Ordering::SeqCst);
        forget(id);
        super::compare(id, &top(1_000_000, 3), Some(0), before);
        let (p, _) = compare(id, &top(2_000_000, 10), Some(0));
        assert!(p.is_none());
        forget(id);
    }

    fn top(at: i64, runs: u64) -> TopStatements {
        TopStatements {
            read_at: Some(at),
            statements: vec![TopStatement {
                id: "a".into(),
                runs,
                total_ms: runs as f64,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn the_catalogs_statements_are_left_out_and_counted() {
        let of = |text: &str| TopStatement {
            text: text.into(),
            ..Default::default()
        };
        let mut list = vec![
            of("SELECT relname FROM pg_catalog.pg_class"),
            of("SELECT * FROM pedidos"),
            of("SHOW server_version"),
        ];
        let d = dbine_drivers::find("postgres").unwrap();
        assert_eq!(without_catalog(&mut list, d.as_ref()), 2);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, "SELECT * FROM pedidos");
    }

    /// Tests have no vault: the snapshots stay in memory, and say so.
    #[test]
    fn a_second_read_is_compared_with_the_first_until_forgotten() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let id = "test-top-statements";
        let (p, _) = compare(id, &top(1_000_000, 3), Some(0));
        assert!(p.is_none());
        let (p, _) = compare(id, &top(2_000_000, 10), Some(0));
        assert_eq!(p.unwrap().statements[0].runs, 7);
        forget(id);
        let (p, _) = compare(id, &top(3_000_000, 20), Some(0));
        assert!(p.is_none());
        forget(id);
    }

    #[test]
    fn losing_the_companys_access_leaves_the_users_own() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let (own, ent) = ("test-top-own", "ent-test-top");
        for id in [own, ent] {
            compare(id, &top(1_000_000, 3), None);
        }
        forget_company();
        assert!(compare(ent, &top(2_000_000, 4), Some(0)).0.is_none());
        assert!(compare(own, &top(2_000_000, 4), Some(0)).0.is_some());
        forget(own);
        forget(ent);
    }
}
