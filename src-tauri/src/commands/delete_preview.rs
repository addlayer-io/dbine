//! What a delete takes with it (docs/delete-preview.md). Before the data
//! grid deletes the rows marked for deletion, its "Guardar" dialog shows the
//! foreign keys that point at them and what each one does: the rows a
//! `CASCADE` deletes (and, in turn, what those take with them), the rows a
//! `SET NULL` / `SET DEFAULT` changes, and the rows that make the delete fail
//! (`RESTRICT` / `NO ACTION`).
//!
//! - The keys are the catalog's, as `database_schema` reports them (the
//!   same the FK jump and the ER diagram read; the grid hands over the copy
//!   it already has), and only on engines that enforce them
//!   (`Capabilities::enforced_foreign_keys`). Per engine, what the
//!   connection says now: SQLite's `PRAGMA foreign_keys`, MySQL's
//!   `foreign_key_checks`, and the keys SQL Server, Oracle and Db2 keep
//!   disabled or not enforced, which act on nothing.
//! - Each table's rows are counted with one `SELECT COUNT(*)` on a read-only
//!   session of its own (`delete-preview:<id>`, which `cancel_query` stops),
//!   through `Session::run_read_only` where the engine enforces the read.
//!   The rows a path of keys reaches are found with nested `EXISTS` down to
//!   the deleted rows, which are matched by the very `WHERE` the driver
//!   writes for the `DELETE` (`Driver::delete_script_typed`). Nothing is
//!   written.
//! - Limits: [`MAX_DEPTH`] levels of cascades, [`MAX_NODES`] tables in the
//!   tree and [`TIME_LIMIT`] for every count together. Past one, the answer
//!   says the count is partial and which limit it hit. A key that leads
//!   back to a table already on its path (a self-reference, a cycle) is
//!   followed like any other: it ends at a level with no rows, or at the
//!   depth limit.

use crate::commands::chart::{self, Fail, Stop};
use crate::commands::schema::driver_of;
use crate::commands::typed_scripts;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use async_trait::async_trait;
use dbine_driver::aggregate::SqlShape;
use dbine_driver::sql::{
    name_tokens, qualified_name, quote_ident, Quote, ScriptDialect, TokenKind,
};
use dbine_driver::{Driver, ForeignKeyDef, ObjectRef, ResultColumn, Session, TableSchema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::State;

/// Levels of cascades followed below the deleted rows.
pub const MAX_DEPTH: usize = 6;
/// Tables (nodes) the tree holds at most.
pub const MAX_NODES: usize = 60;
/// Time for all the counts together.
pub const TIME_LIMIT: Duration = Duration::from_secs(20);
/// Deleted rows matched per count query: more go in several queries whose
/// counts add up (along one path every row hangs from exactly one deleted
/// row, so no row is counted twice).
pub const ROWS_PER_QUERY: usize = 200;

/// What a foreign key does to the rows that reference a deleted row.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeleteAction {
    /// `CASCADE`: they are deleted too (and their own keys act in turn).
    Cascade,
    /// `SET NULL`: they stay, with the key's columns set to NULL.
    SetNull,
    /// `SET DEFAULT`: they stay, with the key's columns set to their default.
    SetDefault,
    /// `RESTRICT` / `NO ACTION` (or no rule, the engines' default): the
    /// delete fails while any of them exists.
    Block,
}

/// The action of a key's `ON DELETE` rule as the catalog spells it
/// (`CASCADE`, `SET_NULL`, `set null`, `NO ACTION`…; `None` = the default).
pub fn action_of(on_delete: Option<&str>) -> DeleteAction {
    let rule = on_delete
        .unwrap_or("")
        .trim()
        .replace('_', " ")
        .to_ascii_uppercase();
    match rule
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .as_str()
    {
        "CASCADE" => DeleteAction::Cascade,
        "SET NULL" => DeleteAction::SetNull,
        "SET DEFAULT" => DeleteAction::SetDefault,
        _ => DeleteAction::Block,
    }
}

/// One foreign key that points at deleted rows, with what it does to the
/// rows of its table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImpactNode {
    /// The table that holds the key (the referencing one).
    pub table: ObjectRef,
    /// The constraint's name, when the engine reports one.
    #[serde(default)]
    pub constraint: Option<String>,
    /// The key's columns in `table`.
    pub columns: Vec<String>,
    /// The columns they reference in the parent (the level above).
    pub ref_columns: Vec<String>,
    pub action: DeleteAction,
    /// The rows of `table` that reference the parent's deleted rows; `None`
    /// when they weren't counted (a limit was hit first, or the count failed).
    #[serde(default)]
    pub rows: Option<u64>,
    /// Why the count failed (the server's message).
    #[serde(default)]
    pub error: Option<String>,
    /// `table` is already above it on its path (a self-reference, a cycle).
    #[serde(default)]
    pub repeated: bool,
    /// Its cascade goes on below, but a limit stopped the tree here.
    #[serde(default)]
    pub truncated: bool,
    /// What the rows this key deletes take with them (only for `Cascade`).
    #[serde(default)]
    pub children: Vec<ImpactNode>,
}

/// The limit that left a preview partial.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    /// [`MAX_DEPTH`] levels of cascades.
    Depth,
    /// [`MAX_NODES`] tables.
    Nodes,
    /// [`TIME_LIMIT`].
    Time,
    /// A count failed (its node says why).
    Failed,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DeletePreview {
    /// The engine enforces its foreign keys and DBine could follow them for
    /// this table; `false`: the grid shows no preview.
    pub supported: bool,
    /// The connection enforces them now; `false` (SQLite's `PRAGMA
    /// foreign_keys`, MySQL's `foreign_key_checks` off): the delete takes
    /// nothing with it and nothing blocks it.
    pub enforced: bool,
    /// The keys that point at the deleted rows, as a tree.
    pub items: Vec<ImpactNode>,
    /// Rows that make the delete fail: those of every `Block` key reached.
    pub blocking: u64,
    /// The first limit hit, when the counts are partial.
    #[serde(default)]
    pub partial: Option<Limit>,
}

/// How the counts find the deleted rows: the identifiers' quote and each
/// row's `WHERE` condition, as the driver writes them for the `DELETE`.
#[derive(Debug, Clone)]
pub struct Plan {
    pub quote: Quote,
    pub wheres: Vec<String>,
}

/// The condition of a `DELETE FROM … WHERE <condition>;` (what finds the
/// row), read with the dialect's tokens so a quoted name or a string that
/// says `WHERE` isn't taken for the keyword.
pub fn where_of(statement: &str, dialect: &ScriptDialect) -> Option<String> {
    let at = name_tokens(statement, dialect).into_iter().find(|t| {
        t.kind == TokenKind::Name && statement[t.start..t.end].eq_ignore_ascii_case("where")
    })?;
    let cond = statement[at.end..].trim().trim_end_matches(';').trim();
    (!cond.is_empty()).then(|| cond.to_string())
}

/// The plan for deleting `keys` from `target`, or `None` where the engine
/// doesn't enforce foreign keys or its `DELETE` can't be matched (not SQL,
/// no `WHERE`).
pub fn plan(
    driver: &dyn Driver,
    target: &ObjectRef,
    keys: &[Vec<(String, Value)>],
    types: &[ResultColumn],
) -> Option<Plan> {
    if !driver.capabilities().enforced_foreign_keys || keys.is_empty() {
        return None;
    }
    let quote = SqlShape::for_dialect(driver.info().dialect)?.quote;
    let dialect = driver.script_dialect();
    let wheres = keys
        .iter()
        .map(|k| {
            let statement =
                typed_scripts::delete(driver, target, std::slice::from_ref(k), types).ok()?;
            where_of(&statement, &dialect)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Plan { quote, wheres })
}

fn eq(a: Option<&str>, b: Option<&str>) -> bool {
    a.unwrap_or("").eq_ignore_ascii_case(b.unwrap_or(""))
}

/// `name` (in `schema`, when given) among the tables: exact first, then
/// ignoring case; without a schema only when the name is unique (as the
/// grid's FK jump finds them).
pub fn find_table<'a>(
    tables: &'a [TableSchema],
    schema: Option<&str>,
    name: &str,
) -> Option<&'a TableSchema> {
    let schema = schema.filter(|s| !s.is_empty());
    let one = |v: Vec<&'a TableSchema>| (v.len() == 1).then(|| v[0]);
    one(tables
        .iter()
        .filter(|t| t.name == name && schema.is_none_or(|s| t.schema.as_deref() == Some(s)))
        .collect())
    .or_else(|| {
        one(tables
            .iter()
            .filter(|t| {
                t.name.eq_ignore_ascii_case(name)
                    && schema.is_none_or(|s| eq(t.schema.as_deref(), Some(s)))
            })
            .collect())
    })
}

/// A key that the engine keeps but doesn't enforce (SQL Server's
/// `NOCHECK`, Oracle's `DISABLED`, Db2's `NOT ENFORCED`): it acts on nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct IdleKey {
    pub schema: Option<String>,
    pub table: String,
    pub name: String,
}

/// A foreign key of `child` that points at a table of the tree.
#[derive(Debug, Clone)]
struct Edge<'a> {
    child: &'a TableSchema,
    fk: &'a ForeignKeyDef,
    ref_columns: Vec<String>,
}

/// The keys of every table that point at `parent` (by its own table, found
/// as `find_table` does), but the idle ones.
fn incoming<'a>(
    tables: &'a [TableSchema],
    parent: &TableSchema,
    idle: &[IdleKey],
) -> Vec<Edge<'a>> {
    let mut out = Vec::new();
    for child in tables {
        for fk in &child.foreign_keys {
            let to = find_table(
                tables,
                fk.ref_schema.as_deref().or(child.schema.as_deref()),
                &fk.ref_table,
            )
            .or_else(|| find_table(tables, None, &fk.ref_table));
            if !to.is_some_and(|t| std::ptr::eq(t, parent)) {
                continue;
            }
            let off = idle.iter().any(|k| {
                fk.name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&k.name))
                    && k.table.eq_ignore_ascii_case(&child.name)
                    && (k.schema.is_none() || eq(k.schema.as_deref(), child.schema.as_deref()))
            });
            if off {
                continue;
            }
            // A key that names no columns (SQLite's bare `REFERENCES t`)
            // references the primary key.
            let ref_columns = if fk.ref_columns.is_empty() {
                parent
                    .primary_key
                    .as_ref()
                    .map(|k| k.columns.clone())
                    .unwrap_or_default()
            } else {
                fk.ref_columns.clone()
            };
            if ref_columns.is_empty() || ref_columns.len() != fk.columns.len() {
                continue;
            }
            out.push(Edge {
                child,
                fk,
                ref_columns,
            });
        }
    }
    out
}

fn name_of(q: Quote, t: &TableSchema) -> String {
    qualified_name(q, t.schema.as_deref().filter(|s| !s.is_empty()), &t.name)
}

/// `SELECT COUNT(*)` of the rows the last key of `path` reaches from the
/// root's rows that match `root_where`: one `EXISTS` per level, each joining
/// a level's key to the level above (`t0` is the root; the root's condition
/// names its columns bare, and they resolve to `t0` in the innermost one).
fn count_sql(q: Quote, root: &TableSchema, root_where: &str, path: &[&Edge]) -> String {
    let mut cond = format!("({root_where})");
    for (k, e) in path.iter().enumerate() {
        let above = if k == 0 { root } else { path[k - 1].child };
        let join =
            e.fk.columns
                .iter()
                .zip(&e.ref_columns)
                .map(|(c, r)| {
                    format!(
                        "t{k}.{} = t{}.{}",
                        quote_ident(q, r),
                        k + 1,
                        quote_ident(q, c)
                    )
                })
                .collect::<Vec<_>>()
                .join(" AND ");
        cond = format!(
            "EXISTS (SELECT 1 FROM {} t{k} WHERE {join} AND {cond})",
            name_of(q, above)
        );
    }
    let last = path.last().map_or(root, |e| e.child);
    format!(
        "SELECT COUNT(*) FROM {} t{} WHERE {cond}",
        name_of(q, last),
        path.len()
    )
}

/// What a count came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Counted {
    Rows(u64),
    /// The statement ran but gave no number (a `PRAGMA` of a build without
    /// the feature answers nothing).
    NoRows,
    Failed(String),
    /// The time ran out (the statement was stopped).
    TimedOut,
    Cancelled,
}

/// Runs the counts (a read-only session; a fake in the tests).
#[async_trait]
pub trait Counter: Send {
    async fn count(&mut self, sql: &str) -> Counted;
}

struct Slot {
    parent: Option<usize>,
    edge: usize,
    depth: usize,
    node: Option<ImpactNode>,
}

fn node_of(e: &Edge) -> ImpactNode {
    ImpactNode {
        table: ObjectRef {
            kind: if e.child.kind.is_empty() {
                "table".into()
            } else {
                e.child.kind.clone()
            },
            schema: e.child.schema.clone(),
            name: e.child.name.clone(),
        },
        constraint: e.fk.name.clone(),
        columns: e.fk.columns.clone(),
        ref_columns: e.ref_columns.clone(),
        action: action_of(e.fk.on_delete.as_deref()),
        rows: None,
        error: None,
        repeated: false,
        truncated: false,
        children: Vec::new(),
    }
}

/// The tree of keys below `root`'s rows matching `plan.wheres`, counted
/// level by level (breadth first, so the levels nearest the delete are
/// counted before a limit hits).
pub async fn walk<C: Counter + ?Sized>(
    tables: &[TableSchema],
    root: &TableSchema,
    plan: &Plan,
    idle: &[IdleKey],
    counter: &mut C,
    deadline: Instant,
) -> CommandResult<DeletePreview> {
    let conds: Vec<String> = plan
        .wheres
        .chunks(ROWS_PER_QUERY)
        .map(|c| {
            c.iter()
                .map(|w| format!("({w})"))
                .collect::<Vec<_>>()
                .join(" OR ")
        })
        .collect();
    let mut partial: Option<Limit> = None;
    let mut edges: Vec<Edge> = Vec::new();
    let mut slots: Vec<Slot> = Vec::new();
    for e in incoming(tables, root, idle) {
        if slots.len() >= MAX_NODES {
            partial.get_or_insert(Limit::Nodes);
            break;
        }
        let node = node_of(&e);
        edges.push(e);
        let edge = edges.len() - 1;
        slots.push(Slot {
            parent: None,
            edge,
            depth: 1,
            node: Some(node),
        });
    }
    let mut i = 0;
    'walk: while i < slots.len() {
        if Instant::now() >= deadline {
            partial.get_or_insert(Limit::Time);
            break;
        }
        // The keys from the root down to this one.
        let mut chain = vec![slots[i].edge];
        let mut up = slots[i].parent;
        while let Some(p) = up {
            chain.push(slots[p].edge);
            up = slots[p].parent;
        }
        chain.reverse();
        let path: Vec<&Edge> = chain.iter().map(|&x| &edges[x]).collect();
        let child = path.last().expect("a slot has its key").child;
        let repeated = std::ptr::eq(child, root)
            || path[..path.len() - 1]
                .iter()
                .any(|e| std::ptr::eq(e.child, child));
        let mut total = 0u64;
        let mut failed = None;
        for cond in &conds {
            match counter
                .count(&count_sql(plan.quote, root, cond, &path))
                .await
            {
                Counted::Rows(n) => total += n,
                Counted::Failed(m) => {
                    failed = Some(m);
                    break;
                }
                Counted::NoRows => {
                    failed = Some(String::new());
                    break;
                }
                Counted::TimedOut => {
                    partial.get_or_insert(Limit::Time);
                    break 'walk;
                }
                Counted::Cancelled => return Err(CommandError::Cancelled),
            }
        }
        let depth = slots[i].depth;
        let action = action_of(edges[slots[i].edge].fk.on_delete.as_deref());
        let mut more: Vec<Edge> = Vec::new();
        let mut truncated = false;
        if failed.is_none() && action == DeleteAction::Cascade && total > 0 {
            more = incoming(tables, child, idle);
            if !more.is_empty() && depth >= MAX_DEPTH {
                partial.get_or_insert(Limit::Depth);
                truncated = true;
                more.clear();
            }
        }
        {
            let node = slots[i].node.as_mut().expect("not taken yet");
            node.repeated = repeated;
            match failed {
                Some(m) => {
                    node.error = Some(m);
                    partial.get_or_insert(Limit::Failed);
                }
                None => node.rows = Some(total),
            }
        }
        for e in more {
            if slots.len() >= MAX_NODES {
                partial.get_or_insert(Limit::Nodes);
                truncated = true;
                break;
            }
            let node = node_of(&e);
            edges.push(e);
            let edge = edges.len() - 1;
            slots.push(Slot {
                parent: Some(i),
                edge,
                depth: depth + 1,
                node: Some(node),
            });
        }
        slots[i].node.as_mut().expect("not taken yet").truncated = truncated;
        i += 1;
    }
    // The arena as a tree: children come after their parent.
    let mut items = Vec::new();
    for j in (0..slots.len()).rev() {
        let node = slots[j].node.take().expect("taken once");
        match slots[j].parent {
            Some(p) => slots[p]
                .node
                .as_mut()
                .expect("parent before")
                .children
                .insert(0, node),
            None => items.insert(0, node),
        }
    }
    let blocking = blocking_rows(&items);
    Ok(DeletePreview {
        supported: true,
        enforced: true,
        items,
        blocking,
        partial,
    })
}

fn blocking_rows(items: &[ImpactNode]) -> u64 {
    items
        .iter()
        .map(|n| {
            let own = if n.action == DeleteAction::Block {
                n.rows.unwrap_or(0)
            } else {
                0
            };
            own + blocking_rows(&n.children)
        })
        .sum()
}

/// The first cell of a count's result as a number.
fn count_of(out: &dbine_driver::QueryOutcome) -> Option<u64> {
    let cell = out
        .results
        .iter()
        .find(|r| !r.columns.is_empty())?
        .rows
        .first()?
        .first()?;
    match cell {
        Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64)),
        Value::String(s) => {
            let s = s.trim();
            s.parse::<u64>().ok().or_else(|| {
                s.parse::<f64>()
                    .ok()
                    .filter(|f| *f >= 0.0)
                    .map(|f| f as u64)
            })
        }
        Value::Bool(b) => Some(u64::from(*b)),
        _ => None,
    }
}

/// The counts on a session, each within what's left of the time.
pub struct SessionCounter<'a> {
    pub driver: &'a dyn Driver,
    pub session: &'a mut dyn Session,
    pub stop: &'a Stop<'a>,
    pub deadline: Instant,
}

impl SessionCounter<'_> {
    async fn read(&mut self, sql: &str) -> Counted {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Counted::TimedOut;
        }
        let run = chart::read(
            self.driver,
            &mut *self.session,
            sql,
            sql,
            1,
            None,
            None,
            self.stop,
        );
        match tokio::time::timeout(left, run).await {
            Err(_) => {
                if let Some(i) = self.stop.interrupter {
                    i();
                }
                Counted::TimedOut
            }
            Ok(Err(Fail::Cancelled)) => Counted::Cancelled,
            Ok(Err(Fail::Refused(m) | Fail::Failed(m))) => Counted::Failed(m),
            Ok(Ok((out, _))) => count_of(&out).map_or(Counted::NoRows, Counted::Rows),
        }
    }
}

#[async_trait]
impl Counter for SessionCounter<'_> {
    async fn count(&mut self, sql: &str) -> Counted {
        self.read(sql).await
    }
}

/// Whether the connection enforces foreign keys now, where the engine lets
/// a connection turn that off: SQLite's `PRAGMA foreign_keys` (0, or no
/// answer from a build without them) and MySQL's `foreign_key_checks`.
/// `None` elsewhere, or when it couldn't be read.
async fn enforced_now(c: &mut SessionCounter<'_>) -> Option<bool> {
    let counted = match c.driver.info().dialect {
        // The setting belongs to the connection: read it on the session's
        // own one (a bare `PRAGMA foreign_keys` only reports), not on the
        // side connection SQLite's reads may use.
        "sqlite" => {
            let left = c.deadline.saturating_duration_since(Instant::now());
            let mut out = dbine_driver::QueryOutcome::default();
            match tokio::time::timeout(left, c.session.execute("PRAGMA foreign_keys", 1, &mut out))
                .await
            {
                Ok(Ok(())) => count_of(&out).map_or(Counted::NoRows, Counted::Rows),
                _ => return None,
            }
        }
        "mysql" => c.read("SELECT @@foreign_key_checks").await,
        _ => return None,
    };
    match counted {
        Counted::Rows(n) => Some(n != 0),
        Counted::NoRows => Some(false),
        _ => None,
    }
}

/// The keys the engine keeps but doesn't enforce, where it can: SQL
/// Server's disabled (`NOCHECK`), Oracle's `DISABLED`, Db2's `NOT
/// ENFORCED`. Empty where it can't tell or the read failed.
async fn idle_keys(c: &mut SessionCounter<'_>) -> Vec<IdleKey> {
    let sql = match (c.driver.info().dialect, c.driver.info().id) {
        ("mssql", _) => {
            "SELECT OBJECT_SCHEMA_NAME(parent_object_id), OBJECT_NAME(parent_object_id), name \
             FROM sys.foreign_keys WHERE is_disabled = 1"
        }
        ("oracle", "oracle") => {
            "SELECT owner, table_name, constraint_name FROM all_constraints \
             WHERE constraint_type = 'R' AND status = 'DISABLED'"
        }
        ("db2", "db2") => {
            "SELECT TRIM(TABSCHEMA), TABNAME, CONSTNAME FROM SYSCAT.TABCONST \
             WHERE TYPE = 'F' AND ENFORCED = 'N'"
        }
        ("spanner", _) => {
            "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS \
             WHERE CONSTRAINT_TYPE = 'FOREIGN KEY' AND ENFORCED = 'NO'"
        }
        _ => return Vec::new(),
    };
    let left = c.deadline.saturating_duration_since(Instant::now());
    let run = chart::read(
        c.driver,
        &mut *c.session,
        sql,
        sql,
        10_000,
        None,
        None,
        c.stop,
    );
    let Ok(Ok((out, _))) = tokio::time::timeout(left, run).await else {
        return Vec::new();
    };
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => Some(s.trim().to_string()),
        _ => None,
    };
    out.results
        .iter()
        .find(|r| !r.columns.is_empty())
        .map(|r| {
            r.rows
                .iter()
                .filter_map(|row| {
                    Some(IdleKey {
                        schema: text(row.first()),
                        table: text(row.get(1))?,
                        name: text(row.get(2))?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The preview on `s` (a read-only session): the root's table among
/// `tables`, the connection's enforcement, its idle keys, then the walk.
pub async fn preview_on(
    driver: &dyn Driver,
    s: &mut dyn Session,
    target: &ObjectRef,
    plan: &Plan,
    tables: &[TableSchema],
    stop: &Stop<'_>,
    deadline: Instant,
) -> CommandResult<DeletePreview> {
    let Some(root) = find_table(tables, target.schema(), &target.name) else {
        return Ok(DeletePreview::default());
    };
    let mut c = SessionCounter {
        driver,
        session: s,
        stop,
        deadline,
    };
    if enforced_now(&mut c).await == Some(false) {
        return Ok(DeletePreview {
            supported: true,
            enforced: false,
            ..Default::default()
        });
    }
    let idle = idle_keys(&mut c).await;
    walk(tables, root, plan, &idle, &mut c, deadline).await
}

#[derive(Deserialize)]
pub struct DeletePreviewArgs {
    /// Names this preview's session (`delete-preview:<id>`): `cancel_query`
    /// with that id stops it.
    pub preview_id: String,
    pub connection_id: String,
    pub database: String,
    /// The table the rows are deleted from.
    pub target: ObjectRef,
    /// The rows marked for deletion, as `update_script`'s `deletes`: each
    /// one's key columns with their values.
    pub keys: Vec<Vec<(String, Value)>>,
    /// The result's columns with their types, as `update_script` takes them.
    #[serde(default)]
    pub types: Vec<ResultColumn>,
    /// The database's tables with their keys, when the grid already has
    /// them (the FK jump's copy); `None` reads them.
    #[serde(default)]
    pub tables: Option<Vec<TableSchema>>,
}

/// What deleting `keys` from `target` takes with it (see the module docs).
/// `supported: false` where the engine has no enforced foreign keys or its
/// delete can't be matched: the grid then shows no preview.
#[tauri::command(rename_all = "camelCase")]
pub async fn delete_preview(
    state: State<'_, AppState>,
    args: DeletePreviewArgs,
) -> CommandResult<DeletePreview> {
    let driver = driver_of(&state, &args.connection_id)?;
    let Some(plan) = plan(driver.as_ref(), &args.target, &args.keys, &args.types) else {
        return Ok(DeletePreview::default());
    };
    let tables = match args.tables {
        Some(t) => t,
        None => {
            state
                .meta_read_on(
                    crate::state::Lane::Long,
                    &args.connection_id,
                    &args.database,
                    crate::commands::explorer::SCHEMA_LIMIT,
                    |s| Box::pin(s.database_schema()),
                )
                .await?
        }
    };
    let deadline = Instant::now() + TIME_LIMIT;
    let key = format!("delete-preview:{}", args.preview_id);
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
        preview_on(
            driver.as_ref(),
            &mut **s,
            &args.target,
            &plan,
            &tables,
            &stop,
            deadline,
        )
        .await
    };
    // Only for this preview (and a stopped count leaves it in an unknown state).
    state
        .sessions
        .remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
    result
}

#[cfg(test)]
#[path = "delete_preview_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "delete_preview_live_tests.rs"]
mod live_tests;
