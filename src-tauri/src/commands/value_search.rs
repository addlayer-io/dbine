//! "Buscar en la base" › Datos (docs/search.md): a value in the data of
//! every table in scope. On a read-only session of its own (`search:<id>`,
//! so the explorer and the tabs stay free), table by table: one call per
//! table, a `value-search-progress` event after each, cancel with
//! `cancel_query` between and during tables, and a time limit per table
//! that interrupts the statement and skips the table.
//!
//! Each table goes the first way that answers: the driver's own search
//! (`Session::search_values`), the generic SQL statement
//! (`value_search::sql`), or one filtered browse per column
//! (`value_search::by_filter`). Engines with key search answer for their
//! whole keyspace in one call.

use crate::commands::schema::driver_of;
use crate::error::CommandResult;
use crate::state::{AppState, JobCancel, SessionEntry};
use dbine_driver::value_search::{
    by_filter, candidates_for, sql, unsearchable_char, ValueColumn, ValueHit, ValueKind,
    ValueMatch, ValueSearch, ValueSearchReport,
};
use dbine_driver::{Driver, Language, ObjectRef, Session, TableSchema};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, State};

#[derive(Deserialize, Clone)]
pub struct ValueSearchArgs {
    pub connection_id: String,
    pub database: String,
    /// The UI's id for this search: its events and `cancel_query`.
    pub search_id: String,
    pub value: String,
    #[serde(default)]
    pub mode: ValueMatch,
    #[serde(default)]
    pub case_sensitive: bool,
    /// Empty: every schema.
    #[serde(default)]
    pub schemas: Vec<String>,
    /// Text the table's name contains, ignoring case; empty: every table.
    #[serde(default)]
    pub table_filter: String,
    /// Empty: all five.
    #[serde(default)]
    pub kinds: Vec<ValueKind>,
    /// 0 → 100; clamped to 1..=1000.
    #[serde(default)]
    pub max_per_table: u32,
    /// 0 → 30; clamped to 1..=600.
    #[serde(default)]
    pub table_time_limit_s: u32,
    /// Engines with key search.
    #[serde(default)]
    pub key_pattern: String,
}

/// Why a table wasn't searched to the end.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The per-table time limit: "omitida (tiempo)".
    Time,
    Error,
}

#[derive(Serialize, Clone, Debug)]
pub struct SkippedTable {
    pub table: ObjectRef,
    pub reason: SkipReason,
    pub message: String,
}

#[derive(Serialize, Default, Debug)]
pub struct ValueSearchResult {
    /// Every hit with its `table` set.
    pub hits: Vec<ValueHit>,
    /// Tables in scope.
    pub tables: usize,
    /// Tables searched to the end.
    pub searched: usize,
    pub skipped: Vec<SkippedTable>,
    /// Tables that reached the per-table maximum.
    pub capped: Vec<ObjectRef>,
    /// The 10,000-hit cap stopped the search.
    pub truncated: bool,
    pub cancelled: bool,
}

/// One table done: what the event carries besides `search_id`.
#[derive(Serialize, Clone, Debug, Default)]
pub struct Step {
    pub done: usize,
    pub total: usize,
    pub hits: Vec<ValueHit>,
    pub skipped: Option<SkippedTable>,
    pub capped: Option<ObjectRef>,
}

#[derive(Serialize, Clone)]
struct Progress<'a> {
    search_id: &'a str,
    #[serde(flatten)]
    step: Step,
}

/// A table to search, with the columns the value can be in.
pub(crate) struct Target {
    pub table: ObjectRef,
    pub columns: Vec<ValueColumn>,
    pub key: Vec<String>,
}

/// How a call raced against its time limit and the cancel ended.
pub(crate) enum Limited<T> {
    Done(T),
    TimedOut,
    Cancelled,
}

/// Hits at most in the whole search.
pub(crate) const TOTAL_CAP: usize = 10_000;
/// How long an interrupted statement has to come back before its session
/// is replaced.
pub(crate) const GRACE: Duration = Duration::from_secs(5);

const PER_TABLE: u32 = 100;
const TIME_LIMIT_S: u32 = 30;

#[tauri::command(rename_all = "camelCase")]
pub async fn search_values(
    app: AppHandle,
    state: State<'_, AppState>,
    args: ValueSearchArgs,
) -> CommandResult<ValueSearchResult> {
    let driver = driver_of(&state, &args.connection_id)?.clone();
    check_value(&args.value, driver.info().language)?;
    let key = format!("search:{}", args.search_id);
    // Registered before connecting: a cancel while the session opens (an
    // SSH tunnel, a slow TLS handshake) or replaces it isn't lost.
    let job = Arc::new(JobCancel::default());
    state.job_cancels.insert(key.clone(), job.clone());
    let result = match state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await
    {
        Ok(_) if job.requested() => Ok(ValueSearchResult {
            cancelled: true,
            ..Default::default()
        }),
        Ok(entry) => run(&app, &state, &key, entry, &job, driver.as_ref(), &args).await,
        Err(e) => Err(e),
    };
    state.sessions.remove(&key);
    state.job_cancels.remove(&key);
    result
}

/// The value can be searched on an engine of `language`: not empty, and,
/// where it is written into a statement the read-only guard checks, without
/// a character the guard refuses.
pub(crate) fn check_value(value: &str, language: Language) -> CommandResult<()> {
    if value.trim().is_empty() {
        return Err(dbine_driver::Error::Query("escribí un valor para buscar".into()).into());
    }
    if matches!(language, Language::Sql | Language::Cql) {
        if let Some(c) = unsearchable_char(value) {
            return Err(dbine_driver::Error::Query(format!(
                "el valor tiene un carácter que no se puede buscar en esta conexión (U+{:04X}): reemplazalo",
                c as u32
            ))
            .into());
        }
    }
    Ok(())
}

async fn run(
    app: &AppHandle,
    state: &AppState,
    key: &str,
    entry: Arc<SessionEntry>,
    job: &JobCancel,
    driver: &dyn Driver,
    args: &ValueSearchArgs,
) -> CommandResult<ValueSearchResult> {
    let emit = |step: Step| {
        let _ = app.emit(
            "value-search-progress",
            Progress {
                search_id: &args.search_id,
                step,
            },
        );
    };
    let template = ValueSearch {
        value: args.value.clone(),
        mode: args.mode,
        case_sensitive: args.case_sensitive,
        limit: match args.max_per_table {
            0 => PER_TABLE,
            n => n.clamp(1, 1000),
        },
        key_pattern: args.key_pattern.clone(),
        time_limit_ms: u64::from(match args.table_time_limit_s {
            0 => TIME_LIMIT_S,
            n => n.clamp(1, 600),
        }) * 1000,
        ..Default::default()
    };

    if driver.key_search().is_some() {
        return search_keys(entry, job, &template, &emit).await;
    }

    let tables = {
        let mut s = entry.session.lock().await;
        read_tables(&mut **s, driver).await?
    };
    let targets = plan_targets(&tables, args, driver.info().dialect);
    emit(Step {
        total: targets.len(),
        ..Default::default()
    });
    let (state, key) = (state.clone(), key.to_string());
    let (connection_id, database) = (args.connection_id.clone(), args.database.clone());
    let mut reopen = move || -> BoxFuture<'static, CommandResult<Arc<SessionEntry>>> {
        let (state, key) = (state.clone(), key.clone());
        let (connection_id, database) = (connection_id.clone(), database.clone());
        // Replaces the entry under `key`: `cancel_query` reaches the new one.
        Box::pin(async move {
            state
                .dedicated_session(&key, &connection_id, &database, true)
                .await
        })
    };
    search_targets(entry, &mut reopen, driver, job, targets, &template, &emit).await
}

/// An engine with key search: its whole keyspace in one call, stopped by
/// the engine at the time limit (partial hits) or, failing that, here.
async fn search_keys(
    entry: Arc<SessionEntry>,
    job: &JobCancel,
    template: &ValueSearch,
    emit: &(dyn Fn(Step) + Send + Sync),
) -> CommandResult<ValueSearchResult> {
    let keyspace = ObjectRef {
        kind: "key".into(),
        schema: None,
        name: template.key_pattern.clone(),
    };
    let skipped_by_time = || SkippedTable {
        table: keyspace.clone(),
        reason: SkipReason::Time,
        message: "omitida (tiempo)".into(),
    };
    let mut out = ValueSearchResult {
        tables: 1,
        ..Default::default()
    };
    let limit = template.time_limit();
    let (outcome, _) = {
        let mut s = entry.session.lock().await;
        within(
            s.search_values(template),
            limit + GRACE,
            GRACE,
            entry.interrupter.as_deref(),
            job,
        )
        .await
    };
    let mut step = Step {
        done: 1,
        total: 1,
        ..Default::default()
    };
    match outcome {
        Limited::Done(Ok(Some(report))) => {
            out.searched = 1;
            let mut hits = report.hits;
            if hits.len() > TOTAL_CAP {
                hits.truncate(TOTAL_CAP);
                out.truncated = true;
            }
            for h in &mut hits {
                if h.table.is_none() {
                    h.table = Some(keyspace.clone());
                }
            }
            if report.timed_out {
                out.skipped.push(skipped_by_time());
                step.skipped = Some(skipped_by_time());
            }
            if report.truncated {
                out.capped.push(keyspace.clone());
                step.capped = Some(keyspace.clone());
            }
            step.hits = hits.clone();
            out.hits = hits;
        }
        Limited::Done(Ok(None)) => {
            return Err(dbine_driver::Error::Unsupported(
                "este motor no busca valores en los datos".into(),
            )
            .into())
        }
        Limited::Done(Err(e)) => return Err(e.into()),
        Limited::TimedOut => {
            out.skipped.push(skipped_by_time());
            step.skipped = Some(skipped_by_time());
        }
        Limited::Cancelled => {
            out.cancelled = true;
            return Ok(out);
        }
    }
    emit(step);
    Ok(out)
}

/// The database's tables with their columns and keys: `database_schema`,
/// else each browsable kind with columns (not views) column by column.
async fn read_tables(s: &mut dyn Session, driver: &dyn Driver) -> CommandResult<Vec<TableSchema>> {
    match s.database_schema().await {
        Ok(tables) => return Ok(tables),
        Err(e) => tracing::debug!("value search: database_schema failed, listing objects: {e}"),
    }
    let kinds: Vec<&str> = driver
        .info()
        .object_kinds
        .iter()
        .filter(|k| k.browsable && k.has_columns && !k.id.contains("view"))
        .map(|k| k.id)
        .collect();
    let mut tables = Vec::new();
    for o in s.list_objects().await? {
        if !kinds.contains(&o.kind.as_str()) {
            continue;
        }
        let obj = ObjectRef {
            kind: o.kind.clone(),
            schema: o.schema.clone(),
            name: o.name.clone(),
        };
        let columns = match s.columns(&obj).await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!("value search: no columns for {}: {e}", o.name);
                continue;
            }
        };
        let key: Vec<String> = columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| c.name.clone())
            .collect();
        tables.push(TableSchema {
            kind: o.kind,
            schema: o.schema,
            name: o.name,
            columns: columns
                .into_iter()
                .map(|c| dbine_driver::ColumnDef {
                    name: c.name,
                    data_type: c.data_type,
                    nullable: c.nullable,
                    ..Default::default()
                })
                .collect(),
            primary_key: (!key.is_empty()).then_some(dbine_driver::KeyDef {
                name: None,
                columns: key,
            }),
            ..Default::default()
        });
    }
    Ok(tables)
}

/// The tables in scope (no views; `schemas` exactly, `table_filter` in the
/// name ignoring case), each with the columns the value can be in (as the
/// engine of `dialect` names their types); a table without any is left out.
pub(crate) fn plan_targets(
    tables: &[TableSchema],
    args: &ValueSearchArgs,
    dialect: &str,
) -> Vec<Target> {
    let filter = args.table_filter.trim().to_lowercase();
    tables
        .iter()
        .filter(|t| !t.kind.contains("view"))
        .filter(|t| {
            args.schemas.is_empty() || t.schema.as_ref().is_some_and(|s| args.schemas.contains(s))
        })
        .filter(|t| filter.is_empty() || t.name.to_lowercase().contains(&filter))
        .filter_map(|t| {
            let columns = candidates_for(
                dialect,
                t.columns
                    .iter()
                    .map(|c| (c.name.as_str(), c.data_type.as_str())),
                &args.value,
                args.mode,
                &args.kinds,
            );
            (!columns.is_empty()).then(|| Target {
                table: ObjectRef {
                    kind: t.kind.clone(),
                    schema: t.schema.clone(),
                    name: t.name.clone(),
                },
                columns,
                key: t
                    .primary_key
                    .as_ref()
                    .map(|k| k.columns.clone())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Races `fut` against `limit` and `cancel`. On timeout or cancel it calls
/// `interrupt` and waits up to `grace` for `fut`; the bool says whether
/// `fut` came back (the session is clean). A cancel already requested
/// returns at once, without starting `fut`.
pub(crate) async fn within<F: Future>(
    fut: F,
    limit: Duration,
    grace: Duration,
    interrupt: Option<&(dyn Fn() + Send + Sync)>,
    cancel: &JobCancel,
) -> (Limited<F::Output>, bool) {
    // The wake-up is enabled before the flag is read: a request in between
    // either sets the flag first or wakes it.
    let mut cancelled = std::pin::pin!(cancel.notified());
    cancelled.as_mut().enable();
    if cancel.requested() {
        return (Limited::Cancelled, true);
    }
    let mut fut = std::pin::pin!(fut);
    let stopped = tokio::select! {
        out = &mut fut => return (Limited::Done(out), true),
        _ = tokio::time::sleep(limit) => Limited::TimedOut,
        _ = cancelled => Limited::Cancelled,
    };
    if let Some(interrupt) = interrupt {
        interrupt();
    }
    let clean = tokio::time::timeout(grace, &mut fut).await.is_ok();
    (stopped, clean)
}

/// Native first (`*native` remembers a `None`), then `sql::run` when
/// `sql::supports(driver.info())`, else `by_filter::run`; dialect `ksql` is
/// `Unsupported` ("ksqlDB espera filas nuevas: no busca en datos guardados").
pub(crate) async fn search_table(
    s: &mut dyn Session,
    driver: &dyn Driver,
    search: &ValueSearch,
    native: &mut Option<bool>,
) -> dbine_driver::Result<ValueSearchReport> {
    if *native != Some(false) {
        match s.search_values(search).await? {
            Some(report) => {
                *native = Some(true);
                return Ok(report);
            }
            None => *native = Some(false),
        }
    }
    let info = driver.info();
    if info.dialect == "ksql" {
        return Err(dbine_driver::Error::Unsupported(
            "ksqlDB espera filas nuevas: no busca en datos guardados".into(),
        ));
    }
    if sql::supports(info) {
        sql::run(s, driver, search).await
    } else {
        by_filter::run(s, driver, search).await
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn search_targets(
    entry: Arc<SessionEntry>,
    reopen: &mut (dyn FnMut() -> BoxFuture<'static, CommandResult<Arc<SessionEntry>>> + Send),
    driver: &dyn Driver,
    job: &JobCancel,
    targets: Vec<Target>,
    template: &ValueSearch,
    emit: &(dyn Fn(Step) + Send + Sync),
) -> CommandResult<ValueSearchResult> {
    search_targets_with(entry, reopen, driver, job, targets, template, emit, GRACE).await
}

/// [`search_targets`] with the grace an interrupted statement gets. The
/// search's own cancel (`job`) is checked before each table, after a
/// session is replaced too.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn search_targets_with(
    mut entry: Arc<SessionEntry>,
    reopen: &mut (dyn FnMut() -> BoxFuture<'static, CommandResult<Arc<SessionEntry>>> + Send),
    driver: &dyn Driver,
    job: &JobCancel,
    targets: Vec<Target>,
    template: &ValueSearch,
    emit: &(dyn Fn(Step) + Send + Sync),
    grace: Duration,
) -> CommandResult<ValueSearchResult> {
    let total = targets.len();
    let limit = template.time_limit();
    let mut out = ValueSearchResult {
        tables: total,
        ..Default::default()
    };
    let mut native = None;
    for (i, target) in targets.into_iter().enumerate() {
        if job.requested() {
            out.cancelled = true;
            break;
        }
        if out.hits.len() >= TOTAL_CAP {
            out.truncated = true;
            break;
        }
        let table = target.table;
        let search = ValueSearch {
            table: Some(table.clone()),
            columns: target.columns,
            key_columns: target.key,
            ..template.clone()
        };
        let (outcome, clean) = {
            let mut s = entry.session.lock().await;
            within(
                search_table(&mut **s, driver, &search, &mut native),
                limit,
                grace,
                entry.interrupter.as_deref(),
                job,
            )
            .await
        };
        let mut step = Step {
            done: i + 1,
            total,
            ..Default::default()
        };
        match outcome {
            Limited::Done(Ok(report)) => {
                out.searched += 1;
                let mut hits = report.hits;
                let room = TOTAL_CAP - out.hits.len();
                if hits.len() > room {
                    hits.truncate(room);
                    out.truncated = true;
                }
                for h in &mut hits {
                    h.table.get_or_insert_with(|| table.clone());
                }
                if report.truncated {
                    out.capped.push(table.clone());
                    step.capped = Some(table.clone());
                }
                step.hits = hits.clone();
                out.hits.extend(hits);
            }
            // A table the engine can't search (or, for some engines, any
            // table) is listed with the reason, like any other error.
            Limited::Done(Err(e)) => {
                let skipped = SkippedTable {
                    table: table.clone(),
                    reason: SkipReason::Error,
                    message: e.to_string(),
                };
                step.skipped = Some(skipped.clone());
                out.skipped.push(skipped);
            }
            Limited::TimedOut => {
                let skipped = SkippedTable {
                    table: table.clone(),
                    reason: SkipReason::Time,
                    message: format!("superó el límite de {} s", limit.as_secs().max(1)),
                };
                step.skipped = Some(skipped.clone());
                out.skipped.push(skipped);
            }
            Limited::Cancelled => {
                out.cancelled = true;
                break;
            }
        }
        emit(step);
        if out.truncated {
            break;
        }
        // A statement that didn't come back leaves the session busy.
        if !clean {
            entry = reopen().await?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CommandError;
    use async_trait::async_trait;
    use dbine_driver::{
        ColumnDef, ColumnFilter, ColumnInfo, ConnectionConfig, DbObject, DriverInfo, Error, Family,
        KeyDef, QueryOutcome, ResultColumn, StatementResult,
    };
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex as StdMutex;
    use tokio::sync::{Mutex, Notify};

    fn args(value: &str) -> ValueSearchArgs {
        ValueSearchArgs {
            connection_id: "c".into(),
            database: "d".into(),
            search_id: "s".into(),
            value: value.into(),
            mode: ValueMatch::Contains,
            case_sensitive: false,
            schemas: vec![],
            table_filter: String::new(),
            kinds: vec![],
            max_per_table: 0,
            table_time_limit_s: 0,
            key_pattern: String::new(),
        }
    }

    fn table(
        kind: &str,
        schema: &str,
        name: &str,
        cols: &[(&str, &str)],
        pk: &[&str],
    ) -> TableSchema {
        TableSchema {
            kind: kind.into(),
            schema: Some(schema.into()),
            name: name.into(),
            columns: cols
                .iter()
                .map(|(n, t)| ColumnDef {
                    name: n.to_string(),
                    data_type: t.to_string(),
                    ..Default::default()
                })
                .collect(),
            primary_key: (!pk.is_empty()).then(|| KeyDef {
                name: None,
                columns: pk.iter().map(|c| c.to_string()).collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn scope_picks_tables_and_columns() {
        let tables = [
            table(
                "table",
                "public",
                "clients",
                &[("name", "text"), ("pic", "bytea"), ("id", "int")],
                &["id"],
            ),
            table("view", "public", "v_clients", &[("name", "text")], &[]),
            table("table", "sales", "orders", &[("note", "varchar(20)")], &[]),
            table("table", "audit", "log", &[("data", "bytea")], &[]),
        ];
        let a = ValueSearchArgs {
            schemas: vec!["public".into()],
            table_filter: "CLI".into(),
            ..args("ana")
        };
        let t = plan_targets(&tables, &a, "postgres");
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].table.name, "clients");
        assert_eq!(t[0].table.schema.as_deref(), Some("public"));
        let cols: Vec<&str> = t[0].columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols, ["name"]);
        assert_eq!(t[0].key, ["id"]);
        let names: Vec<String> = plan_targets(&tables, &args("ana"), "postgres")
            .iter()
            .map(|t| format!("{}.{}", t.table.schema.as_deref().unwrap(), t.table.name))
            .collect();
        assert_eq!(names, ["public.clients", "sales.orders"]);
    }

    #[test]
    fn values_the_guard_would_refuse_are_refused_up_front() {
        let e = check_value("a\u{a0}b", Language::Sql).unwrap_err();
        assert!(e.to_string().contains("U+00A0"), "{e}");
        assert!(check_value("   ", Language::Json).is_err());
        assert!(check_value("a\u{a0}b", Language::Json).is_ok());
        assert!(check_value("50%_off!'\"\\;--", Language::Sql).is_ok());
    }

    #[tokio::test]
    async fn a_slow_call_times_out_and_says_whether_the_session_is_clean() {
        let (limit, grace) = (Duration::from_millis(50), Duration::from_millis(200));
        let cancel = JobCancel::default();
        // An interrupter that makes the statement come back.
        let stop = Arc::new(Notify::new());
        let fired = Arc::new(AtomicUsize::new(0));
        let interrupt = {
            let (stop, fired) = (stop.clone(), fired.clone());
            move || {
                fired.fetch_add(1, Ordering::SeqCst);
                stop.notify_one();
            }
        };
        let (r, clean) = within(stop.notified(), limit, grace, Some(&interrupt), &cancel).await;
        assert!(matches!(r, Limited::TimedOut));
        assert!(clean);
        assert_eq!(fired.load(Ordering::SeqCst), 1);
        // Nothing stops it.
        let (r, clean) = within(
            tokio::time::sleep(Duration::from_secs(10)),
            limit,
            grace,
            None,
            &cancel,
        )
        .await;
        assert!(matches!(r, Limited::TimedOut));
        assert!(!clean);
        // In time.
        let (r, clean) = within(
            tokio::time::sleep(Duration::from_millis(1)),
            limit,
            grace,
            None,
            &cancel,
        )
        .await;
        assert!(matches!(r, Limited::Done(())));
        assert!(clean);
        // Cancelled.
        let cancel = Arc::new(JobCancel::default());
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            c.request();
        });
        let (r, _) = within(
            tokio::time::sleep(Duration::from_secs(10)),
            Duration::from_secs(5),
            Duration::from_millis(20),
            None,
            &cancel,
        )
        .await;
        assert!(matches!(r, Limited::Cancelled));
    }

    #[tokio::test]
    async fn a_cancel_before_the_wait_is_not_lost() {
        // Requested between the loop's check and the wait: still seen, and
        // the call doesn't start.
        let cancel = JobCancel::default();
        cancel.request();
        let started = AtomicUsize::new(0);
        let (r, clean) = within(
            async {
                started.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(10)).await
            },
            Duration::from_secs(2),
            Duration::from_millis(20),
            None,
            &cancel,
        )
        .await;
        assert!(matches!(r, Limited::Cancelled));
        assert!(clean);
        assert_eq!(started.load(Ordering::SeqCst), 0);
    }

    fn info(id: &'static str, language: Language, dialect: &'static str) -> DriverInfo {
        DriverInfo {
            tls: Default::default(),
            tls_port: None,
            id,
            name: "Fake",
            family: Family::Relational,
            language,
            dialect,
            default_port: 0,
            fields: vec![],
            databases_label: "",
            has_schemas: true,
            object_kinds: vec![],
        }
    }

    /// A driver that says who it is; its grid filters refuse every column.
    struct FakeDriver(DriverInfo);

    #[async_trait]
    impl Driver for FakeDriver {
        fn info(&self) -> &DriverInfo {
            &self.0
        }
        async fn connect(
            &self,
            _: &ConnectionConfig,
            _: Option<&str>,
        ) -> dbine_driver::Result<Box<dyn Session>> {
            Err(Error::Unsupported("test".into()))
        }
        fn filtered_browse(&self, _: &str, f: &[ColumnFilter]) -> dbine_driver::Result<String> {
            Err(Error::Unsupported(format!("no filtra {}", f[0].column)))
        }
    }

    /// What the fake session does.
    #[derive(Clone, Default)]
    struct Script {
        /// `search_values` answers this many hits (native), else `None`.
        native_hits: Option<usize>,
        /// `execute` never ends.
        hang: bool,
        /// Texts `execute` ran, and `search_values` calls.
        log: Arc<StdMutex<Vec<String>>>,
    }

    struct FakeSession(Script);

    #[async_trait]
    impl Session for FakeSession {
        async fn server_version(&mut self) -> dbine_driver::Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> dbine_driver::Result<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&mut self) -> dbine_driver::Result<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn columns(&mut self, _: &ObjectRef) -> dbine_driver::Result<Vec<ColumnInfo>> {
            Ok(vec![])
        }
        async fn definition(&mut self, _: &ObjectRef) -> dbine_driver::Result<Option<String>> {
            Ok(None)
        }
        fn browse_query(&self, o: &ObjectRef, n: u32) -> String {
            format!("browse {} {n}", o.name)
        }
        async fn execute(
            &mut self,
            text: &str,
            _: usize,
            out: &mut QueryOutcome,
        ) -> dbine_driver::Result<()> {
            self.0.log.lock().unwrap().push(text.to_string());
            if self.0.hang {
                std::future::pending::<()>().await;
            }
            out.results.push(StatementResult {
                columns: vec![
                    ResultColumn::new("name", ""),
                    ResultColumn::new("dbine_m1", ""),
                ],
                rows: vec![vec![json!("Ana"), json!(1)]],
                ..Default::default()
            });
            Ok(())
        }
        async fn search_values(
            &mut self,
            search: &ValueSearch,
        ) -> dbine_driver::Result<Option<ValueSearchReport>> {
            let Some(n) = self.0.native_hits else {
                return Ok(None);
            };
            let name = search
                .table
                .as_ref()
                .map(|t| t.name.clone())
                .unwrap_or_default();
            self.0.log.lock().unwrap().push(format!("native {name}"));
            Ok(Some(ValueSearchReport {
                hits: (0..n)
                    .map(|i| ValueHit {
                        column: "name".into(),
                        value: format!("{name} {i}"),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }))
        }
    }

    fn entry(script: Script) -> Arc<SessionEntry> {
        Arc::new(SessionEntry {
            connection_id: "c".into(),
            database: "d".into(),
            session: Mutex::new(Box::new(FakeSession(script)) as Box<dyn Session>),
            cancel: Notify::new(),
            cancelled: Default::default(),
            interrupter: None,
            autocommit: Default::default(),
            switched_to: Default::default(),
            process_id: Default::default(),
        })
    }

    fn target(name: &str) -> Target {
        Target {
            table: ObjectRef {
                kind: "table".into(),
                schema: Some("public".into()),
                name: name.into(),
            },
            columns: vec![ValueColumn {
                name: "name".into(),
                data_type: "text".into(),
                kind: ValueKind::Text,
            }],
            key: vec![],
        }
    }

    fn template(time_limit_ms: u64) -> ValueSearch {
        ValueSearch {
            value: "ana".into(),
            time_limit_ms,
            ..Default::default()
        }
    }

    fn no_reopen() -> BoxFuture<'static, CommandResult<Arc<SessionEntry>>> {
        Box::pin(std::future::ready(Err(CommandError::Internal(
            "no session should be replaced".into(),
        ))))
    }

    #[tokio::test]
    async fn native_first_then_generic() {
        let pg = FakeDriver(info("postgres", Language::Sql, "postgres"));
        let script = Script::default();
        let mut s = FakeSession(script.clone());
        let mut native = None;
        let search = ValueSearch {
            table: Some(target("t").table),
            columns: target("t").columns,
            ..template(1000)
        };
        let r = search_table(&mut s, &pg, &search, &mut native)
            .await
            .unwrap();
        assert_eq!(native, Some(false));
        assert!(script.log.lock().unwrap()[0].starts_with("SELECT"));
        assert_eq!(r.hits.len(), 1);
        // A driver with its own search: nothing executed.
        let script = Script {
            native_hits: Some(2),
            ..Default::default()
        };
        let mut s = FakeSession(script.clone());
        let mut native = None;
        let r = search_table(&mut s, &pg, &search, &mut native)
            .await
            .unwrap();
        assert_eq!(native, Some(true));
        assert_eq!(r.hits.len(), 2);
        assert_eq!(*script.log.lock().unwrap(), ["native t"]);
        // ksqlDB keeps no data to search.
        let ksql = FakeDriver(info("ksqldb", Language::Sql, "ksql"));
        let e = search_table(
            &mut FakeSession(Script::default()),
            &ksql,
            &search,
            &mut None,
        )
        .await
        .unwrap_err();
        assert!(matches!(e, Error::Unsupported(_)));
    }

    #[tokio::test]
    async fn a_slow_table_is_skipped_and_the_next_runs_on_a_fresh_session() {
        let pg = FakeDriver(info("postgres", Language::Sql, "postgres"));
        let slow = entry(Script {
            hang: true,
            ..Default::default()
        });
        let fresh_log = Arc::new(StdMutex::new(Vec::new()));
        let reopened = Arc::new(AtomicUsize::new(0));
        let mut reopen = {
            let (fresh_log, reopened) = (fresh_log.clone(), reopened.clone());
            move || -> BoxFuture<'static, CommandResult<Arc<SessionEntry>>> {
                reopened.fetch_add(1, Ordering::SeqCst);
                let log = fresh_log.clone();
                Box::pin(async move {
                    Ok(entry(Script {
                        log,
                        ..Default::default()
                    }))
                })
            }
        };
        let steps = StdMutex::new(Vec::new());
        let r = search_targets_with(
            slow,
            &mut reopen,
            &pg,
            &JobCancel::default(),
            vec![target("t1"), target("t2")],
            &template(50),
            &|s| steps.lock().unwrap().push(s),
            Duration::from_millis(50),
        )
        .await
        .unwrap();
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.skipped[0].table.name, "t1");
        assert_eq!(r.skipped[0].reason, SkipReason::Time);
        assert_eq!(r.hits.len(), 1);
        assert_eq!(r.hits[0].table.as_ref().unwrap().name, "t2");
        assert_eq!(reopened.load(Ordering::SeqCst), 1);
        assert_eq!(fresh_log.lock().unwrap().len(), 1);
        assert_eq!((r.tables, r.searched), (2, 1));
        let steps = steps.lock().unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].skipped.as_ref().unwrap().reason, SkipReason::Time);
        assert_eq!((steps[1].done, steps[1].total), (2, 2));
        assert_eq!(steps[1].hits.len(), 1);
    }

    #[tokio::test]
    async fn the_total_cap_stops_the_search() {
        let pg = FakeDriver(info("postgres", Language::Sql, "postgres"));
        let script = Script {
            native_hits: Some(6000),
            ..Default::default()
        };
        let r = search_targets(
            entry(script.clone()),
            &mut no_reopen,
            &pg,
            &JobCancel::default(),
            vec![target("t1"), target("t2"), target("t3")],
            &template(1000),
            &|_| {},
        )
        .await
        .unwrap();
        assert!(r.truncated);
        assert_eq!(r.hits.len(), TOTAL_CAP);
        assert_eq!(*script.log.lock().unwrap(), ["native t1", "native t2"]);
    }

    #[tokio::test]
    async fn a_table_the_engine_cant_search_is_listed_as_skipped() {
        // Every table, the first one too: the search goes on and lists them.
        let cql = FakeDriver(info("cassandra", Language::Cql, ""));
        let r = search_targets(
            entry(Script::default()),
            &mut no_reopen,
            &cql,
            &JobCancel::default(),
            vec![target("t1"), target("t2")],
            &template(1000),
            &|_| {},
        )
        .await
        .unwrap();
        let skipped: Vec<(&str, &SkipReason, &str)> = r
            .skipped
            .iter()
            .map(|s| (s.table.name.as_str(), &s.reason, s.message.as_str()))
            .collect();
        assert_eq!(
            skipped,
            [
                ("t1", &SkipReason::Error, "no filtra name"),
                ("t2", &SkipReason::Error, "no filtra name")
            ]
        );
        assert_eq!((r.tables, r.searched), (2, 0));
    }

    #[tokio::test]
    async fn a_cancelled_search_stops_before_the_next_table() {
        let pg = FakeDriver(info("postgres", Language::Sql, "postgres"));
        let job = JobCancel::default();
        job.request();
        let r = search_targets(
            entry(Script::default()),
            &mut no_reopen,
            &pg,
            &job,
            vec![target("t1")],
            &template(1000),
            &|_| {},
        )
        .await
        .unwrap();
        assert!(r.cancelled);
        assert_eq!(r.searched, 0);
    }

    #[tokio::test]
    async fn a_cancel_while_the_session_is_replaced_stops_the_search() {
        // The first table hangs and its session is replaced; the cancel
        // arrives meanwhile, when the new session isn't registered yet.
        let pg = FakeDriver(info("postgres", Language::Sql, "postgres"));
        let job = Arc::new(JobCancel::default());
        let fresh_log = Arc::new(StdMutex::new(Vec::new()));
        let mut reopen = {
            let (job, fresh_log) = (job.clone(), fresh_log.clone());
            move || -> BoxFuture<'static, CommandResult<Arc<SessionEntry>>> {
                job.request();
                let log = fresh_log.clone();
                Box::pin(async move {
                    Ok(entry(Script {
                        log,
                        ..Default::default()
                    }))
                })
            }
        };
        let r = search_targets_with(
            entry(Script {
                hang: true,
                ..Default::default()
            }),
            &mut reopen,
            &pg,
            &job,
            vec![target("t1"), target("t2")],
            &template(50),
            &|_| {},
            Duration::from_millis(50),
        )
        .await
        .unwrap();
        assert!(r.cancelled);
        assert!(fresh_log.lock().unwrap().is_empty(), "t2 was searched");
    }

    #[test]
    fn a_cancel_reaches_a_search_still_connecting() {
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        let job = Arc::new(JobCancel::default());
        state.job_cancels.insert("search:s1".into(), job.clone());
        // No session under the key yet: it is still connecting.
        crate::commands::query::cancel_session(&state, "search:s1");
        assert!(job.requested());
    }
}
