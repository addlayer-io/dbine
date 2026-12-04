//! "Comparar esquemas": load two databases' schemas, compare them, and
//! apply the changes the user carried from one side to the other.
//!
//! Comparing and planning are pure (the UI keeps both schemas and edits its
//! copies); only loading and running touch the servers.

use crate::commands::ai::AiRuntime;
use crate::commands::ai_task::{self, Asker};
use crate::commands::schema::driver_of;
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_driver::{kinds, Driver, ObjectRef, QueryOutcome, SyncScript, TableChange, TableSchema};
use dbine_schema::compare::{CodeObject, CompareOptions, CompareResult, DbModel, Status};
use dbine_schema::renames::{self, RenameHint};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

/// Kinds compared by their source.
pub(crate) const CODE_KINDS: &[&str] = &[
    kinds::VIEW,
    kinds::MATERIALIZED_VIEW,
    kinds::PROCEDURE,
    kinds::FUNCTION,
    kinds::TRIGGER,
    kinds::SEQUENCE,
    kinds::SYNONYM,
    kinds::TYPE,
    DOMAIN,
    FULLTEXT_CATALOG,
    FULLTEXT_STOPLIST,
    // SQLite's FTS / R*Tree tables; ClickHouse's dictionaries.
    "virtual_table",
    "dictionary",
];
/// Domains, where the engine keeps them apart from types (H2).
const DOMAIN: &str = "domain";
/// SQL Server's full-text catalogs and stoplists.
const FULLTEXT_CATALOG: &str = "fulltext_catalog";
const FULLTEXT_STOPLIST: &str = "fulltext_stoplist";
/// What tables use (column types, defaults, full-text indexes): created
/// before the tables, dropped after them.
pub(crate) const TABLE_PREREQS: &[&str] = &[
    kinds::TYPE,
    DOMAIN,
    kinds::SEQUENCE,
    FULLTEXT_CATALOG,
    FULLTEXT_STOPLIST,
];
/// Their definition makes them as they should be whether they exist or not
/// (the server won't drop one an index still uses).
const IN_PLACE: &[&str] = &[FULLTEXT_CATALOG, FULLTEXT_STOPLIST];

#[derive(Deserialize)]
pub struct LoadArgs {
    pub connection_id: String,
    pub database: String,
    /// Only these schemas (all when empty).
    #[serde(default)]
    pub schemas: Vec<String>,
}

#[derive(Serialize)]
pub struct Loaded {
    #[serde(flatten)]
    pub model: DbModel,
    /// Objects whose source couldn't be read.
    pub warnings: Vec<String>,
    /// The server's product and version, when it says (kept in snapshots).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn schema_compare_load(
    state: State<'_, AppState>,
    args: LoadArgs,
) -> CommandResult<Loaded> {
    load_model(&state, args).await
}

/// A database's tables and code objects, as the comparison reads them.
pub(crate) async fn load_model(state: &AppState, args: LoadArgs) -> CommandResult<Loaded> {
    let driver = driver_of(state, &args.connection_id)?;
    let schemas = args.schemas.clone();
    let wanted = move |s: &Option<String>| {
        schemas.is_empty() || s.as_deref().is_some_and(|s| schemas.iter().any(|w| w == s))
    };
    let (tables, objects, warnings, engine_version) = state
        .meta_read_on(
            crate::state::Lane::Long,
            &args.connection_id,
            &args.database,
            crate::commands::explorer::SCHEMA_LIMIT,
            move |s| {
                Box::pin(async move {
                    let tables: Vec<TableSchema> = s
                        .database_schema()
                        .await?
                        .into_iter()
                        .filter(|t| wanted(&t.schema))
                        .collect();
                    let mut objects = Vec::new();
                    let mut warnings = Vec::new();
                    for o in s.list_objects().await? {
                        if !CODE_KINDS.contains(&o.kind.as_str()) || !wanted(&o.schema) {
                            continue;
                        }
                        let r = ObjectRef {
                            kind: o.kind.clone(),
                            schema: o.schema.clone(),
                            name: o.name.clone(),
                        };
                        match s.definition(&r).await {
                            Ok(Some(definition)) => objects.push(CodeObject {
                                kind: o.kind,
                                schema: o.schema,
                                name: o.name,
                                definition,
                            }),
                            Ok(None) => {}
                            Err(e) => warnings.push(format!("{}: {e}", o.name)),
                        }
                    }
                    let engine_version = s.server_version().await.ok();
                    Ok((tables, objects, warnings, engine_version))
                })
            },
        )
        .await?;
    Ok(Loaded {
        model: DbModel {
            driver: driver.info().id.to_string(),
            tables,
            objects,
            scope: None,
        },
        warnings,
        engine_version,
    })
}

#[derive(Deserialize)]
pub struct CompareArgs {
    pub left: DbModel,
    pub right: DbModel,
    #[serde(default)]
    pub options: CompareOptions,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn schema_compare(args: CompareArgs) -> CommandResult<CompareResult> {
    Ok(dbine_schema::compare::compare(
        &args.left,
        &args.right,
        &args.options,
    ))
}

#[derive(Deserialize)]
pub struct AiRenamesArgs {
    pub left: DbModel,
    pub right: DbModel,
    #[serde(default)]
    pub options: CompareOptions,
    pub asker: Asker,
    /// The connections the two sides were read from: the company's AI
    /// policy is checked on them.
    pub connections: Vec<String>,
    /// A side is a snapshot or folder taken from one of the company's
    /// connections: the same policy applies.
    #[serde(default)]
    pub company_snapshot: bool,
    /// A side is a file (a snapshot, a folder or a git revision): while a
    /// signed-in profile forbids the AI, it counts as the company's whatever
    /// the file says.
    #[serde(default)]
    pub file_side: bool,
}

/// Probable renames the structure can't tell (`nombre` and `name`), asked of
/// the AI. Only names and types go: never data. What comes back is checked
/// against what was asked, and the UI offers each pair as a rename the user
/// reviews and runs.
#[tauri::command(rename_all = "camelCase")]
pub async fn schema_compare_ai_renames(
    state: State<'_, AppState>,
    ai: State<'_, AiRuntime>,
    args: AiRenamesArgs,
) -> CommandResult<Vec<RenameHint>> {
    for c in &args.connections {
        crate::enterprise::refuse_ai_if_not_allowed(&state.store, c)?;
    }
    crate::enterprise::refuse_ai_for_company_snapshot(
        args.company_snapshot,
        renames_file_side(&args.left, &args.right, args.file_side),
    )?;
    let result = dbine_schema::compare::compare(&args.left, &args.right, &args.options);
    let Some(question) = renames::question(&args.left, &args.right, &result, &result.renames)
    else {
        return Ok(Vec::new());
    };
    let run = ai_task::Run::start(&args.asker.run_id);
    let p = args.asker.prompts();
    let user = ai_task::fit(&question.text, args.asker.budget(), p, "task.more_lines");
    ai_task::ask(
        &ai,
        &args.asker,
        &run.cancel,
        p.text("compare.renames_system").to_string(),
        user,
        |text| renames::read(ai_task::json_in(text)?, &question),
    )
    .await
}

/// A side is a file: the UI says so, and only file sides carry a scope
/// (a live side's never does), so a scoped model counts too.
pub(crate) fn renames_file_side(left: &DbModel, right: &DbModel, hint: bool) -> bool {
    hint || left.scope.is_some() || right.scope.is_some()
}

#[derive(Deserialize)]
pub struct ConvertArgs {
    pub from_driver: String,
    pub to_driver: String,
    pub tables: Vec<TableSchema>,
    /// The schema they go to on the other side.
    pub target_schema: Option<String>,
}

#[derive(Serialize)]
pub struct Converted {
    pub tables: Vec<TableSchema>,
    /// What didn't carry over exactly.
    pub warnings: Vec<String>,
}

/// Tables in another engine's terms, to carry them across engines.
#[tauri::command(rename_all = "camelCase")]
pub async fn schema_compare_convert(args: ConvertArgs) -> CommandResult<Converted> {
    if args.from_driver == args.to_driver {
        let tables = args
            .tables
            .into_iter()
            .map(|t| TableSchema {
                schema: args.target_schema.clone().or(t.schema.clone()),
                ..t
            })
            .collect();
        return Ok(Converted {
            tables,
            warnings: Vec::new(),
        });
    }
    let mut opts = dbine_schema::Options {
        target_schema: args.target_schema,
        ..Default::default()
    };
    if let Some(d) = dbine_drivers::find(&args.to_driver) {
        opts = opts.for_target(&**d);
    }
    let c = dbine_schema::convert(&args.tables, &args.from_driver, &args.to_driver, &opts)
        .map_err(|e| CommandError::BadRequest(format!("{e:?}")))?;
    let warnings = c
        .issues
        .iter()
        .filter(|i| i.severity != dbine_schema::Severity::Info)
        .map(|i| i.message.clone())
        .collect();
    Ok(Converted {
        tables: c.tables,
        warnings,
    })
}

/// A view, procedure… to create, drop or replace.
#[derive(Deserialize, Clone)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ObjectChange {
    Create { object: CodeObject },
    Drop { object: CodeObject },
    Replace { object: CodeObject },
}

#[derive(Deserialize)]
pub struct ScriptArgs {
    pub connection_id: String,
    #[serde(default)]
    pub tables: Vec<TableChange>,
    #[serde(default)]
    pub objects: Vec<ObjectChange>,
    /// The target's views as they'll be: the ones over a table whose columns
    /// change are dropped first and made again after (most engines refuse to
    /// change a column a view uses).
    #[serde(default)]
    pub views: Vec<CodeObject>,
}

/// The target's script for the changes: code objects that go first, the
/// tables, then the code objects that come (views over the new columns).
#[tauri::command(rename_all = "camelCase")]
pub async fn schema_sync_script(
    state: State<'_, AppState>,
    args: ScriptArgs,
) -> CommandResult<SyncScript> {
    sync_script(&state, args)
}

pub(crate) fn sync_script(state: &AppState, args: ScriptArgs) -> CommandResult<SyncScript> {
    let driver = driver_of(state, &args.connection_id)?;
    script_of(driver.as_ref(), &args.tables, args.objects, &args.views)
}

/// What makes a target like a source: the scheduled step's, the command
/// line's.
pub(crate) struct SyncPlan {
    pub tables: Vec<TableChange>,
    pub objects: Vec<ObjectChange>,
    /// The target's views, for the ones over a table that changes.
    pub views: Vec<CodeObject>,
    /// Objects only the target has (dropped only with `include_drops`).
    pub only_target: u64,
    /// Tables and code objects that aren't equal; what lies outside a
    /// side's scope isn't compared.
    pub differences: usize,
}

/// The plan that makes `target` like `source`: tables to create, alter or
/// drop, code objects to create, replace or drop. When pairing ignores the
/// schema, what's carried over takes the target's (`target_schemas` when it
/// has no table to tell it).
pub(crate) fn sync_plan(
    source: &DbModel,
    target: &DbModel,
    options: &CompareOptions,
    include_drops: bool,
    target_schemas: &[String],
) -> SyncPlan {
    let result = dbine_schema::compare::compare(source, target, options);
    let target_schema = target
        .tables
        .iter()
        .find_map(|t| t.schema.clone())
        .or_else(|| target_schemas.first().cloned());
    let retarget = |mut t: TableSchema, like: Option<&TableSchema>| {
        if options.ignore_schema {
            t.schema = like.map_or(target_schema.clone(), |l| l.schema.clone());
        }
        t
    };
    let mut tables = Vec::new();
    let mut only_target = 0u64;
    for d in &result.tables {
        let l = d.left.and_then(|i| source.tables.get(i));
        let r = d.right.and_then(|i| target.tables.get(i));
        match (d.status, l, r) {
            (Status::Changed, Some(l), Some(r)) => tables.push(TableChange::Alter {
                old: r.clone(),
                new: retarget(l.clone(), Some(r)),
            }),
            (Status::OnlyLeft, Some(l), _) => tables.push(TableChange::Create {
                table: retarget(l.clone(), None),
            }),
            (Status::OnlyRight, _, Some(r)) => {
                only_target += 1;
                if include_drops {
                    tables.push(TableChange::Drop { table: r.clone() });
                }
            }
            _ => {}
        }
    }
    let carried = |o: &CodeObject, like: Option<&CodeObject>| {
        let mut o = o.clone();
        if options.ignore_schema {
            o.schema = like.map_or(target_schema.clone(), |l| l.schema.clone());
        }
        o
    };
    let mut objects = Vec::new();
    for d in &result.objects {
        let l = d.left.and_then(|i| source.objects.get(i));
        let r = d.right.and_then(|i| target.objects.get(i));
        match (d.status, l, r) {
            (Status::Changed, Some(l), Some(r)) => objects.push(ObjectChange::Replace {
                object: carried(l, Some(r)),
            }),
            (Status::OnlyLeft, Some(l), _) => objects.push(ObjectChange::Create {
                object: carried(l, None),
            }),
            (Status::OnlyRight, _, Some(r)) => {
                only_target += 1;
                if include_drops {
                    objects.push(ObjectChange::Drop { object: r.clone() });
                }
            }
            _ => {}
        }
    }
    let differences = result
        .tables
        .iter()
        .filter(|t| t.status != Status::Equal)
        .count()
        + result
            .objects
            .iter()
            .filter(|o| o.status != Status::Equal)
            .count();
    SyncPlan {
        tables,
        objects,
        views: target
            .objects
            .iter()
            .filter(|o| o.kind == kinds::VIEW)
            .cloned()
            .collect(),
        only_target,
        differences,
    }
}

/// [`sync_script`] for a driver rather than a connection: a snapshot's or a
/// folder's target has none.
pub(crate) fn sync_script_for(driver: &dyn Driver, plan: &SyncPlan) -> CommandResult<SyncScript> {
    script_of(driver, &plan.tables, plan.objects.clone(), &plan.views)
}

/// The script's `.sql` file: its warnings as comments, what only the target
/// has and isn't dropped, then each statement with the driver's separator.
pub(crate) fn script_file_text(
    driver: &dyn Driver,
    script: &SyncScript,
    only_target: u64,
    include_drops: bool,
) -> String {
    let sep = driver.script_separator();
    let mut body = String::new();
    for w in &script.warnings {
        body.push_str(&format!(
            "-- {}\n",
            crate::commands::scripts::comment_text(w)
        ));
    }
    if !include_drops && only_target > 0 {
        let what = if only_target == 1 {
            "1 objeto está".to_string()
        } else {
            format!("{only_target} objetos están")
        };
        body.push_str(&format!(
            "-- {what} solo en el destino: no se borran (opción «Incluir borrados»).\n"
        ));
    }
    body.push('\n');
    for st in &script.statements {
        let t = st.trim_end();
        if sep.is_empty() {
            body.push_str(t);
            body.push_str(if t.ends_with(';') { "\n\n" } else { ";\n\n" });
        } else {
            body.push_str(&format!("{t}\n{sep}\n\n"));
        }
    }
    body
}

/// The script for these changes on `driver`: code objects that go first,
/// the tables, then the code objects that come (views over new columns).
fn script_of(
    driver: &dyn Driver,
    tables: &[TableChange],
    objects: Vec<ObjectChange>,
    views: &[CodeObject],
) -> CommandResult<SyncScript> {
    let mut objects = objects;
    let extra = dependent_views(tables, &objects, views);
    let note = (!extra.is_empty()).then(|| {
        format!(
            "Se borran y se vuelven a crear las vistas que usan las tablas modificadas: {}.",
            extra
                .iter()
                .map(|o| match o {
                    ObjectChange::Replace { object }
                    | ObjectChange::Drop { object }
                    | ObjectChange::Create { object } => object.name.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        )
    });
    let unmade = views_on_dropped_columns(tables, &extra);
    objects.extend(extra);
    let mut script = plan(driver, tables, &objects)?;
    script.warnings.extend(note);
    script.warnings.extend(unmade);
    let triggers = rebuilt_triggers(tables, &script.statements, &objects, views);
    if !triggers.is_empty() {
        script.warnings.push(format!(
            "Se vuelven a crear los triggers de las tablas que se reconstruyen: {}.",
            triggers
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
        script
            .statements
            .extend(triggers.iter().map(|o| o.definition.trim().to_string()));
    }
    Ok(script)
}

/// The views made again around the ALTERs that name a column the change
/// drops: if they use it, creating them again fails.
fn views_on_dropped_columns(tables: &[TableChange], extra: &[ObjectChange]) -> Vec<String> {
    let mut out = Vec::new();
    for ch in extra {
        let ObjectChange::Replace { object: v } = ch else {
            continue;
        };
        for t in tables {
            let TableChange::Alter { old, new } = t else {
                continue;
            };
            if !mentions(&v.definition, &new.name) {
                continue;
            }
            for c in old.columns.iter().filter(|o| {
                !new.columns
                    .iter()
                    .any(|n| n.name.eq_ignore_ascii_case(&o.name))
            }) {
                if mentions(&v.definition, &c.name) {
                    out.push(format!(
                        "La vista «{}» nombra la columna {}.{}, que se borra: si la usa, no se va a poder volver a crear. Borrala o cambiala antes de sincronizar.",
                        v.name, new.name, c.name
                    ));
                }
            }
        }
    }
    out
}

/// The side's triggers on tables the script rebuilds (new table, copy,
/// drop, rename: SQLite and the like), which go with the dropped original
/// and are made again after it. Not the ones the changes already drop or
/// make.
fn rebuilt_triggers<'a>(
    tables: &[TableChange],
    statements: &[String],
    objects: &[ObjectChange],
    side: &'a [CodeObject],
) -> Vec<&'a CodeObject> {
    let rebuilt: Vec<&TableSchema> = tables
        .iter()
        .filter_map(|c| match c {
            TableChange::Alter { new, .. }
                if statements
                    .iter()
                    .any(|s| mentions(s, &format!("{}__dbine_new", new.name))) =>
            {
                Some(new)
            }
            _ => None,
        })
        .collect();
    if rebuilt.is_empty() {
        return Vec::new();
    }
    let handled = |t: &CodeObject| {
        objects.iter().any(|o| match o {
            ObjectChange::Create { object }
            | ObjectChange::Drop { object }
            | ObjectChange::Replace { object } => {
                object.kind == t.kind
                    && object.name.eq_ignore_ascii_case(&t.name)
                    && object.schema == t.schema
            }
        })
    };
    let bare = |n: &str| {
        n.rsplit('.')
            .next()
            .unwrap_or(n)
            .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'))
            .to_lowercase()
    };
    side.iter()
        .filter(|o| o.kind == kinds::TRIGGER && !handled(o))
        .filter(|o| {
            pg::trigger_tables(&o.definition).iter().any(|(t, _)| {
                rebuilt.iter().any(|r| {
                    bare(t) == r.name.to_lowercase()
                        && (o.schema.is_none() || r.schema.is_none() || o.schema == r.schema)
                })
            })
        })
        .collect()
}

/// Definitions ordered so that one naming another comes after it (a domain
/// over an enum, a composite using a domain…); a cycle keeps its order.
fn by_dependency(items: Vec<(String, String)>) -> Vec<String> {
    let order = dependency_order(
        &items
            .iter()
            .map(|(n, t)| (n.as_str(), t.as_str()))
            .collect::<Vec<_>>(),
        false,
    );
    let mut items: Vec<Option<String>> = items.into_iter().map(|(_, t)| Some(t)).collect();
    order.into_iter().filter_map(|i| items[i].take()).collect()
}

/// The order of `(name, text)` items so that one whose text names another
/// comes after it, or before it with `dependents_first` (to drop them).
/// Items nothing orders keep their place; a cycle is broken at its first
/// item.
fn dependency_order(items: &[(&str, &str)], dependents_first: bool) -> Vec<usize> {
    use std::collections::{BTreeSet, HashSet};
    let n = items.len();
    // Each text's words, once: thousands of routines would be too many
    // substring searches.
    let words: Vec<HashSet<String>> = items
        .iter()
        .map(|(_, t)| {
            t.to_lowercase()
                .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect()
        })
        .collect();
    let names: Vec<String> = items.iter().map(|(name, _)| name.to_lowercase()).collect();
    let names_in = |i: usize, j: usize| {
        let name = &names[j];
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            words[i].contains(name)
        } else {
            mentions(items[i].1, items[j].0)
        }
    };
    // `waits[a]`: how many items must go before `a`; `unblocks[b]`: the ones waiting on `b`.
    let mut waits = vec![0usize; n];
    let mut unblocks: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        // Same-named objects (a trigger on two tables) each name the other.
        for j in (0..n).filter(|&j| names[j] != names[i] && names_in(i, j)) {
            let (first, then) = if dependents_first { (i, j) } else { (j, i) };
            waits[then] += 1;
            unblocks[first].push(then);
        }
    }
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| waits[i] == 0).collect();
    let mut left: BTreeSet<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n);
    while let Some(&next) = ready.iter().next().or_else(|| left.iter().next()) {
        ready.remove(&next);
        left.remove(&next);
        out.push(next);
        for &k in &unblocks[next] {
            waits[k] = waits[k].saturating_sub(1);
            if waits[k] == 0 && left.contains(&k) {
                ready.insert(k);
            }
        }
    }
    out
}

/// Whether `text` names `name` as a whole word (any case).
fn mentions(text: &str, name: &str) -> bool {
    let (t, n) = (text.to_lowercase(), name.to_lowercase());
    let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$');
    let mut from = 0;
    while let Some(i) = t[from..].find(&n) {
        let at = from + i;
        if !word(t[..at].chars().last()) && !word(t[at + n.len()..].chars().next()) {
            return true;
        }
        from = at + n.len();
    }
    false
}

/// Views over tables whose columns are dropped or change type, not already
/// being changed: made again around the ALTERs. Views over dropped tables
/// only go.
fn dependent_views(
    tables: &[TableChange],
    objects: &[ObjectChange],
    views: &[CodeObject],
) -> Vec<ObjectChange> {
    let touched: Vec<(&str, bool)> = tables
        .iter()
        .filter_map(|c| match c {
            TableChange::Drop { table } => Some((table.name.as_str(), true)),
            TableChange::Alter { old, new } => {
                let reshaped = old.columns.iter().any(|o| {
                    new.columns
                        .iter()
                        .find(|n| n.name.eq_ignore_ascii_case(&o.name))
                        .is_none_or(|n| {
                            n.data_type
                                .to_lowercase()
                                .split_whitespace()
                                .collect::<String>()
                                != o.data_type
                                    .to_lowercase()
                                    .split_whitespace()
                                    .collect::<String>()
                        })
                });
                reshaped.then_some((new.name.as_str(), false))
            }
            TableChange::Create { .. } => None,
        })
        .collect();
    let handled = |v: &CodeObject| {
        objects.iter().any(|o| match o {
            ObjectChange::Create { object }
            | ObjectChange::Drop { object }
            | ObjectChange::Replace { object } => {
                object.kind == v.kind
                    && object.name.eq_ignore_ascii_case(&v.name)
                    && object.schema == v.schema
            }
        })
    };
    views
        .iter()
        .filter(|v| (v.kind == kinds::VIEW || v.kind == kinds::MATERIALIZED_VIEW) && !handled(v))
        .filter_map(|v| {
            let hit: Vec<bool> = touched
                .iter()
                .filter(|(t, _)| mentions(&v.definition, t))
                .map(|(_, dropped)| *dropped)
                .collect();
            if hit.is_empty() {
                None
            } else if hit.iter().any(|d| *d) {
                Some(ObjectChange::Drop { object: v.clone() })
            } else {
                Some(ObjectChange::Replace { object: v.clone() })
            }
        })
        .collect()
}

fn plan(
    driver: &dyn Driver,
    tables: &[TableChange],
    objects: &[ObjectChange],
) -> CommandResult<SyncScript> {
    // Each change's kind (Redis applies its search indexes', not its
    // keys').
    let kinds_sync = tables.iter().all(|c| match c {
        TableChange::Create { table } | TableChange::Drop { table } => {
            driver.supports_schema_sync_for(&table.kind)
        }
        TableChange::Alter { old, new } => {
            driver.supports_schema_sync_for(&old.kind) && driver.supports_schema_sync_for(&new.kind)
        }
    });
    let tables_part = if tables.is_empty() {
        SyncScript::default()
    } else if kinds_sync {
        driver.sync_script(tables)?
    } else {
        return Err(CommandError::BadRequest(format!(
            "{} no aplica cambios de esquema desde DBine",
            driver.info().name
        )));
    };
    Ok(plan_around(driver, tables_part, objects))
}

/// The code objects' drops and creates around `middle` (the tables' changes,
/// a rename…): drops first (dependents before what they use), then the
/// prerequisites, `middle`, the creates (what's used first), and the
/// prerequisites only dropped. `middle`'s warnings are kept.
pub(crate) fn plan_around(
    driver: &dyn Driver,
    middle: SyncScript,
    objects: &[ObjectChange],
) -> SyncScript {
    let mut script = middle;
    // Drops as (object, statements): ordered once all are known.
    let mut before: Vec<(&CodeObject, Vec<String>)> = Vec::new();
    let mut early = Vec::new();
    let mut after: Vec<&CodeObject> = Vec::new();
    let mut late: Vec<(&CodeObject, Vec<String>)> = Vec::new();
    let mut dropped: Vec<&CodeObject> = Vec::new();
    for ch in objects {
        let (o, drop, create) = match ch {
            ObjectChange::Create { object } => (object, false, true),
            ObjectChange::Drop { object } => (object, true, false),
            ObjectChange::Replace { object } => (object, true, true),
        };
        let prereq = TABLE_PREREQS.contains(&o.kind.as_str());
        if drop && !(create && IN_PLACE.contains(&o.kind.as_str())) {
            match drop_statements(driver, o, true) {
                // Only dropped: after the tables that may still use it.
                Some(s) if prereq && !create => late.push((o, s)),
                Some(s) => before.push((o, s)),
                None => script.warnings.push(format!(
                    "{}: este motor no permite borrarlo desde DBine.",
                    o.name
                )),
            }
        }
        if drop && !create {
            dropped.push(o);
        }
        if create {
            let d = o.definition.trim().to_string();
            if prereq {
                early.push((o.name.clone(), d));
            } else {
                after.push(o);
            }
        }
    }
    if !dropped.is_empty() {
        script.warnings.push(dropped_warning(&dropped));
    }
    let tables_part = std::mem::take(&mut script.statements);
    let early = by_dependency(early);
    // A trigger before its function, a view before the view it reads.
    let drops = |list: Vec<(&CodeObject, Vec<String>)>| {
        let order = dependency_order(
            &list
                .iter()
                .map(|(o, _)| (o.name.as_str(), o.definition.as_str()))
                .collect::<Vec<_>>(),
            true,
        );
        let mut list: Vec<Option<Vec<String>>> = list.into_iter().map(|(_, s)| Some(s)).collect();
        let mut seen = std::collections::HashSet::new();
        // Same-named triggers on several tables come as one object per table.
        order
            .into_iter()
            .filter_map(|i| list[i].take())
            .flatten()
            .filter(|s| seen.insert(s.clone()))
            .collect::<Vec<_>>()
    };
    let creates = dependency_order(
        &after
            .iter()
            .map(|o| (o.name.as_str(), o.definition.as_str()))
            .collect::<Vec<_>>(),
        false,
    )
    .into_iter()
    .map(|i| after[i].definition.trim().to_string());
    script.statements = drops(before)
        .into_iter()
        .chain(early)
        .chain(tables_part)
        .chain(creates)
        .chain(drops(late))
        .collect();
    script
}

/// What goes in Spanish, for the warning.
fn kind_label(kind: &str) -> &str {
    match kind {
        kinds::VIEW => "la vista",
        kinds::MATERIALIZED_VIEW => "la vista materializada",
        kinds::PROCEDURE => "el procedimiento",
        kinds::FUNCTION => "la función",
        kinds::TRIGGER => "el trigger",
        kinds::SEQUENCE => "la secuencia",
        kinds::SYNONYM => "el sinónimo",
        kinds::TYPE => "el tipo",
        DOMAIN => "el dominio",
        FULLTEXT_CATALOG => "el catálogo de texto completo",
        FULLTEXT_STOPLIST => "la lista de palabras irrelevantes",
        "virtual_table" => "la tabla virtual",
        "dictionary" => "el diccionario",
        _ => "el objeto",
    }
}

/// Names what's dropped for good (not the ones made again).
fn dropped_warning(dropped: &[&CodeObject]) -> String {
    const SHOWN: usize = 10;
    let mut names: Vec<String> = dropped
        .iter()
        .take(SHOWN)
        .map(|o| format!("{} «{}»", kind_label(&o.kind), o.name))
        .collect();
    if dropped.len() > SHOWN {
        names.push(format!("y {} más", dropped.len() - SHOWN));
    }
    format!(
        "Se borran {}: revisá que nada más dependa de ellos.",
        names.join(", ")
    )
}

/// The statements that drop `o`. Most engines name it and that's it;
/// PostgreSQL drops a trigger `ON` its table, and same-named functions (or
/// procedures) one signature at a time, since the bare name is ambiguous.
/// Also the database script's (`scripts::generate`), which says whether
/// they take `IF EXISTS`.
pub(crate) fn drop_statements(
    driver: &dyn Driver,
    o: &CodeObject,
    if_exists: bool,
) -> Option<Vec<String>> {
    let r = ObjectRef {
        kind: o.kind.clone(),
        schema: o.schema.clone(),
        name: o.name.clone(),
    };
    let plain = crate::commands::scripts::drop_other(driver, &r, if_exists)?;
    if driver.info().dialect != "postgres" {
        return Some(vec![plain]);
    }
    let if_exists = if plain.contains(" IF EXISTS ") {
        "IF EXISTS "
    } else {
        ""
    };
    let quote = |s: &str| dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, s);
    match o.kind.as_str() {
        kinds::TRIGGER => {
            let tables = pg::trigger_tables(&o.definition);
            if tables.is_empty() {
                return Some(vec![plain]);
            }
            Some(
                tables
                    .into_iter()
                    .map(|(t, qualified)| {
                        let table = match (&o.schema, qualified) {
                            (Some(s), false) => format!("{}.{t}", quote(s)),
                            _ => t,
                        };
                        format!("DROP TRIGGER {if_exists}{} ON {table};", quote(&o.name))
                    })
                    .collect(),
            )
        }
        // Overloads (all of them in the definition) one by one, whether
        // dropped for good or to be created again (CockroachDB refuses a
        // bare name that has several).
        kinds::FUNCTION | kinds::PROCEDURE => {
            let sigs = pg::signatures(&o.definition);
            if sigs.len() < 2 {
                return Some(vec![plain]);
            }
            Some(
                sigs.into_iter()
                    .map(|(keyword, sig)| format!("DROP {keyword} {if_exists}{sig};"))
                    .collect(),
            )
        }
        _ => Some(vec![plain]),
    }
}

/// Reading PostgreSQL's own DDL (`pg_get_triggerdef`, `pg_get_functiondef`)
/// at the top level: strings, quoted names, dollar-quoted bodies and
/// comments are skipped whole.
mod pg {
    #[derive(Clone, Copy, PartialEq)]
    enum Tok {
        Word,
        Quoted,
        Literal,
        Punct(char),
    }

    struct Token {
        tok: Tok,
        start: usize,
        end: usize,
    }

    fn tokens(text: &str) -> Vec<Token> {
        let b = text.as_bytes();
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            let start = i;
            let tok = if c.is_ascii_whitespace() {
                i += 1;
                continue;
            } else if text[i..].starts_with("--") {
                i = text[i..].find('\n').map_or(b.len(), |n| i + n);
                continue;
            } else if text[i..].starts_with("/*") {
                i = text[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
                continue;
            } else if c == b'\'' || c == b'"' {
                // Doubled quotes stay inside.
                i += 1;
                loop {
                    match b.get(i) {
                        None => break,
                        Some(&q) if q == c && b.get(i + 1) == Some(&c) => i += 2,
                        Some(&q) if q == c => {
                            i += 1;
                            break;
                        }
                        Some(_) => i += 1,
                    }
                }
                if c == b'"' {
                    Tok::Quoted
                } else {
                    Tok::Literal
                }
            } else if c == b'$' && dollar_tag(&text[i..]).is_some() {
                let tag = dollar_tag(&text[i..]).unwrap_or_default();
                i += tag.len();
                i = text[i..].find(tag).map_or(b.len(), |n| i + n + tag.len());
                Tok::Literal
            } else if word(c) {
                while i < b.len() && word(b[i]) {
                    i += 1;
                }
                Tok::Word
            } else {
                let ch = text[i..].chars().next().unwrap_or(' ');
                i += ch.len_utf8();
                Tok::Punct(ch)
            };
            out.push(Token { tok, start, end: i });
        }
        out
    }

    /// `$tag$` (or `$$`) at the start of `s`.
    fn dollar_tag(s: &str) -> Option<&str> {
        let rest = &s[1..];
        let end = rest.find('$')?;
        let tag = &rest[..end];
        (tag.is_empty()
            || (!tag.starts_with(|c: char| c.is_ascii_digit())
                && tag.chars().all(|c| c.is_alphanumeric() || c == '_')))
        .then(|| &s[..end + 2])
    }

    fn is(text: &str, t: &Token, w: &str) -> bool {
        t.tok == Tok::Word && text[t.start..t.end].eq_ignore_ascii_case(w)
    }

    /// A dotted name from `i`: its text, whether it's qualified, and where it ends.
    fn name_at(text: &str, toks: &[Token], i: usize) -> Option<(String, bool, usize)> {
        let part = |k: usize| {
            toks.get(k)
                .filter(|t| matches!(t.tok, Tok::Word | Tok::Quoted))
        };
        let first = part(i)?;
        let mut end = i;
        while toks.get(end + 1).is_some_and(|t| t.tok == Tok::Punct('.')) && part(end + 2).is_some()
        {
            end += 2;
        }
        Some((
            text[first.start..toks[end].end].to_string(),
            end > i,
            end + 1,
        ))
    }

    /// The tables of each `CREATE … TRIGGER … ON <table>` (several when
    /// same-named triggers were read together), as written, and whether
    /// the name carries its schema.
    pub fn trigger_tables(text: &str) -> Vec<(String, bool)> {
        let toks = tokens(text);
        let mut out = Vec::new();
        let mut i = 0;
        while i < toks.len() {
            if !is(text, &toks[i], "TRIGGER")
                || !toks[..i]
                    .iter()
                    .rev()
                    .take(3)
                    .any(|t| is(text, t, "CREATE"))
            {
                i += 1;
                continue;
            }
            // ON is reserved: no bare event column is called that.
            let Some(on) = (i + 1..toks.len()).find(|&k| is(text, &toks[k], "ON")) else {
                break;
            };
            match name_at(text, &toks, on + 1) {
                Some((table, qualified, end)) => {
                    out.push((table, qualified));
                    i = end;
                }
                None => i = on + 1,
            }
        }
        out
    }

    /// Each `CREATE [OR REPLACE] FUNCTION|PROCEDURE name(args)` header as
    /// (keyword, `name(args)` without the defaults), ready for a DROP.
    pub fn signatures(text: &str) -> Vec<(&'static str, String)> {
        let toks = tokens(text);
        let mut out = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            let keyword = if is(text, t, "FUNCTION") {
                "FUNCTION"
            } else if is(text, t, "PROCEDURE") {
                "PROCEDURE"
            } else {
                continue;
            };
            let created = (i >= 1 && is(text, &toks[i - 1], "CREATE"))
                || (i >= 3
                    && is(text, &toks[i - 1], "REPLACE")
                    && is(text, &toks[i - 3], "CREATE"));
            if !created {
                continue;
            }
            let Some((name, _, open)) = name_at(text, &toks, i + 1) else {
                continue;
            };
            if toks.get(open).is_none_or(|t| t.tok != Tok::Punct('(')) {
                continue;
            }
            let mut args = Vec::new();
            let mut arg: Option<(usize, usize)> = None;
            let mut defaulted = false;
            let mut depth = 0;
            let mut closed = false;
            for t in &toks[open + 1..] {
                match t.tok {
                    Tok::Punct('(') => depth += 1,
                    Tok::Punct(')') if depth == 0 => {
                        closed = true;
                        break;
                    }
                    Tok::Punct(')') => depth -= 1,
                    Tok::Punct(',') if depth == 0 => {
                        args.extend(arg.take());
                        defaulted = false;
                        continue;
                    }
                    _ => {}
                }
                if depth == 0 && (is(text, t, "DEFAULT") || t.tok == Tok::Punct('=')) {
                    defaulted = true;
                }
                if !defaulted {
                    arg = Some((arg.map_or(t.start, |a| a.0), t.end));
                }
            }
            if !closed {
                continue;
            }
            args.extend(arg);
            let args: Vec<&str> = args.iter().map(|&(a, b)| text[a..b].trim()).collect();
            out.push((keyword, format!("{name}({})", args.join(", "))));
        }
        out
    }
}

#[derive(Deserialize)]
pub struct RunArgs {
    pub connection_id: String,
    pub database: String,
    pub statements: Vec<String>,
    /// For `cancel_query` (`sync:<run_id>`).
    pub run_id: String,
    /// All or nothing: in one transaction, rolled back on an error or a
    /// cancel, where the engine runs DDL inside one ("Renombrar…": manual
    /// transactions and `RenameSpec::transactional`). Otherwise statement
    /// by statement, as always.
    #[serde(default)]
    pub atomic: bool,
    /// A database rename: DBine's own sessions on that database (tabs,
    /// explorer, metadata) are closed first, or they hold it open (and the
    /// engine refuses or ends them anyway).
    #[serde(default)]
    pub close_database: Option<String>,
    /// The user confirmed a production run (the run confirmation, or the
    /// designer's and rename's typed name).
    #[serde(default)]
    pub confirm_production: bool,
    /// The UI's verdict that the database is production (a project
    /// environment that asks before running); the connection's tags are
    /// checked here either way.
    #[serde(default)]
    pub production: bool,
}

#[derive(Serialize)]
pub struct RunResult {
    /// How many statements ran.
    pub done: usize,
    /// The one that failed, and why (the rest didn't run).
    pub failed: Option<(usize, String)>,
    /// An atomic run that failed was rolled back: nothing changed.
    pub rolled_back: bool,
    /// A production run that wasn't confirmed: nothing ran. These are the
    /// statements to confirm; the UI asks, then runs again with
    /// `confirm_production`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs_confirmation: Vec<SyncConfirmItem>,
}

/// One statement of a production sync to confirm.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SyncConfirmItem {
    /// Its position in `statements`.
    pub index: usize,
    /// Its leading keyword, uppercase (`CREATE`, `ALTER`, `DROP`…).
    pub keyword: String,
    /// A DROP, a TRUNCATE or an UPDATE/DELETE without WHERE.
    pub destructive: bool,
}

/// `Some(items)` when a run on production hasn't been confirmed: every
/// statement (a sync changes structure), with its leading keyword and
/// whether it destroys something. Production is the connection's tags, or
/// the UI's `production` (a project environment).
pub(crate) fn production_gate(
    driver: &dyn Driver,
    tags: &[String],
    args: &RunArgs,
) -> Option<Vec<SyncConfirmItem>> {
    if args.confirm_production || !(args.production || dbine_core::production::is_production(tags))
    {
        return None;
    }
    let dialect = driver.script_dialect();
    Some(
        args.statements
            .iter()
            .enumerate()
            .map(|(index, st)| SyncConfirmItem {
                index,
                keyword: dbine_driver::sql::leading_keyword(st, &dialect)
                    .or_else(|| st.split_whitespace().next().map(str::to_string))
                    .unwrap_or_default()
                    .to_uppercase(),
                destructive: !crate::commands::query::destructive(driver, st).is_empty(),
            })
            .collect(),
    )
}

/// `schema-sync-progress`: statements run so far in `run_id`. The first one
/// (`done: 0`) also says the run's session is registered, so a cancel sent
/// from then on reaches it.
#[derive(Serialize, Clone)]
struct SyncProgress<'a> {
    run_id: &'a str,
    done: usize,
    total: usize,
}

/// Minimum gap between two progress events of one run (the last one always goes).
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(150);

fn refuse_read_only(conn: &dbine_core::SavedConnection) -> CommandResult<()> {
    if conn.config.read_only {
        return Err(CommandError::BadRequest(format!(
            "«{}» es de solo lectura: no se pueden aplicar cambios",
            conn.name
        )));
    }
    Ok(())
}

/// Run `statements` on a live database under `key` (`cancel_query` stops
/// it), stopping at the first error; all or nothing with `atomic` where the
/// engine has manual transactions and runs DDL inside one. Refused on
/// read-only connections. `progress(done)` once the session is registered
/// (0) and after each statement. Shared by [`schema_sync_run`] and
/// `dbine compare --apply`; the production check is the caller's.
pub(crate) async fn run_sync(
    state: &AppState,
    key: &str,
    connection_id: &str,
    database: &str,
    statements: &[String],
    atomic: bool,
    progress: &(dyn Fn(usize) + Send + Sync),
) -> CommandResult<RunResult> {
    let conn = state
        .store
        .get_connection(connection_id)?
        .ok_or_else(|| CommandError::NotFound("conexión inexistente".into()))?;
    refuse_read_only(&conn)?;
    let driver = crate::commands::schema::driver_of(state, connection_id)?;
    let atomic = atomic
        && driver.supports_manual_transactions()
        && driver.rename_spec().is_some_and(|s| s.transactional);
    let entry = state
        .dedicated_session(key, connection_id, database, false)
        .await?;
    if atomic {
        if let Err(e) = entry.session.lock().await.set_autocommit(false).await {
            state.sessions.remove(key);
            return Err(e.into());
        }
    }
    let total = statements.len();
    progress(0);
    let mut done = 0;
    let mut failed = None;
    for (i, sql) in statements.iter().enumerate() {
        if entry.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            failed = Some((i, "cancelado".to_string()));
            break;
        }
        let mut s = entry.session.lock().await;
        let mut out = QueryOutcome::default();
        let r = s
            .execute(sql, 0, &mut out)
            .await
            .map_err(|e| e.to_string())
            .and_then(|_| match out.error.take() {
                Some(e) => Err(e),
                None => Ok(()),
            });
        match r {
            Ok(()) => done += 1,
            Err(e) => {
                failed = Some((i, e));
                break;
            }
        }
        drop(s);
        progress(done);
    }
    let mut rolled_back = false;
    if atomic {
        let mut s = entry.session.lock().await;
        if failed.is_none() {
            if let Err(e) = s.commit().await {
                failed = Some((total, e.to_string()));
            }
        }
        if failed.is_some() {
            rolled_back = s.rollback().await.is_ok();
        }
    }
    state.sessions.remove(key);
    Ok(RunResult {
        done,
        failed,
        rolled_back,
        needs_confirmation: Vec::new(),
    })
}

/// Run the script on the target, statement by statement; stops at the first
/// error. Refused on read-only connections.
#[tauri::command(rename_all = "camelCase")]
pub async fn schema_sync_run(
    app: AppHandle,
    state: State<'_, AppState>,
    args: RunArgs,
) -> CommandResult<RunResult> {
    let conn = state
        .store
        .get_connection(&args.connection_id)?
        .ok_or_else(|| CommandError::NotFound("conexión inexistente".into()))?;
    refuse_read_only(&conn)?;
    let driver = crate::commands::schema::driver_of(&state, &args.connection_id)?;
    // Production asks first: nothing runs, no session opens.
    if let Some(items) = production_gate(driver.as_ref(), &conn.tags, &args) {
        return Ok(RunResult {
            done: 0,
            failed: None,
            rolled_back: false,
            needs_confirmation: items,
        });
    }
    if let Some(db) = args.close_database.as_deref().filter(|d| !d.is_empty()) {
        state
            .sessions
            .retain(|_, e| !(e.connection_id == args.connection_id && e.database == db));
    }
    let key = format!("sync:{}", args.run_id);
    let total = args.statements.len();
    let emit = |done| {
        let _ = app.emit(
            "schema-sync-progress",
            SyncProgress {
                run_id: &args.run_id,
                done,
                total,
            },
        );
    };
    // The first event says the session is registered (a cancel reaches it
    // from then on); then at most one per PROGRESS_EVERY, and the last.
    let last = std::sync::Mutex::new(std::time::Instant::now());
    let progress = |done: usize| {
        let Ok(mut last) = last.lock() else { return };
        if done == 0 || last.elapsed() >= PROGRESS_EVERY {
            emit(done);
            *last = std::time::Instant::now();
        }
    };
    let ran = run_sync(
        &state,
        &key,
        &args.connection_id,
        &args.database,
        &args.statements,
        args.atomic,
        &progress,
    )
    .await?;
    emit(ran.done);
    Ok(ran)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The AI renames' file-side rule doesn't hang on the UI's hint alone:
    /// a scoped model is a file side.
    #[test]
    fn a_scoped_side_is_a_file_side_for_the_ai() {
        let args: AiRenamesArgs = serde_json::from_value(serde_json::json!({
            "left": {"driver": "postgres", "tables": [], "objects": [],
                     "scope": {"schemas": "all", "kinds": "all", "objects": "all"}},
            "right": {"driver": "sqlite", "tables": [], "objects": []},
            "asker": {"provider": "embedded", "model": null, "ui_language": "es", "run_id": "r"},
            "connections": ["personal"],
            "file_side": false
        }))
        .unwrap();
        assert!(renames_file_side(&args.left, &args.right, args.file_side));
        assert!(renames_file_side(&args.right, &args.left, false));
        let live = DbModel {
            driver: "sqlite".into(),
            ..Default::default()
        };
        assert!(!renames_file_side(&live, &live, false));
        assert!(renames_file_side(&live, &live, true));
        // And with a profile that forbids the AI, that call is refused.
        assert!(crate::enterprise::refuse_ai_for_files_in(
            args.company_snapshot,
            renames_file_side(&args.left, &args.right, args.file_side),
            Some((true, false))
        )
        .is_err());
    }

    fn tbl(name: &str, ty: &str) -> TableSchema {
        TableSchema {
            kind: "table".into(),
            name: name.into(),
            columns: vec![dbine_driver::ColumnDef {
                name: "a".into(),
                data_type: ty.into(),
                nullable: true,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn sqlite(tables: Vec<TableSchema>) -> DbModel {
        DbModel {
            driver: "sqlite".into(),
            tables,
            ..Default::default()
        }
    }

    /// `create t1`, `alter t2`, `drop t3`: what a plan does to each table.
    fn ops(p: &SyncPlan) -> Vec<String> {
        p.tables
            .iter()
            .map(|c| match c {
                TableChange::Create { table } => format!("create {}", table.name),
                TableChange::Alter { new, .. } => format!("alter {}", new.name),
                TableChange::Drop { table } => format!("drop {}", table.name),
            })
            .collect()
    }

    /// The plan the scheduled step and the command line share.
    #[test]
    fn sync_plan_matches_the_step() {
        let source = sqlite(vec![tbl("t1", "integer"), tbl("t2", "integer")]);
        let target = sqlite(vec![tbl("t2", "text"), tbl("t3", "integer")]);
        let o = CompareOptions::default();
        let p = sync_plan(&source, &target, &o, false, &[]);
        assert_eq!(ops(&p), ["create t1", "alter t2"]);
        assert_eq!((p.only_target, p.differences), (1, 3));
        let p = sync_plan(&source, &target, &o, true, &[]);
        assert_eq!(ops(&p), ["create t1", "alter t2", "drop t3"]);
    }

    #[test]
    fn sync_plan_never_drops_outside_scope() {
        use dbine_schema::scope::{ObjectKey, Pick, Scope};
        let mut source = sqlite(vec![tbl("t1", "integer"), tbl("t2", "integer")]);
        source.scope = Some(Scope {
            schemas: Pick::All,
            kinds: Pick::All,
            objects: Pick::Only(
                ["t1", "t2"]
                    .iter()
                    .map(|n| ObjectKey {
                        schema: None,
                        kind: "table".into(),
                        name: n.to_string(),
                    })
                    .collect(),
            ),
        });
        let target = sqlite(vec![
            tbl("t1", "integer"),
            tbl("t2", "integer"),
            tbl("t9", "integer"),
        ]);
        let p = sync_plan(&source, &target, &CompareOptions::default(), true, &[]);
        assert!(ops(&p).is_empty(), "{:?}", ops(&p));
        assert_eq!((p.only_target, p.differences), (0, 0));
    }

    /// A snapshot's or folder's target has no connection: its driver writes.
    #[test]
    fn sync_script_for_a_snapshot_driver() {
        let pg = dbine_drivers::find("postgres").unwrap();
        let mut t = tbl("Pedidos", "integer");
        t.schema = Some("public".into());
        let source = DbModel {
            driver: "postgres".into(),
            tables: vec![t],
            ..Default::default()
        };
        let target = DbModel {
            driver: "postgres".into(),
            ..Default::default()
        };
        let p = sync_plan(&source, &target, &CompareOptions::default(), false, &[]);
        let script = sync_script_for(pg.as_ref(), &p).unwrap();
        let all = script.statements.join("\n");
        assert!(
            all.contains("CREATE TABLE") && all.contains("\"Pedidos\""),
            "{all}"
        );
    }

    #[test]
    fn script_file_text_uses_the_separator() {
        let script = SyncScript {
            statements: vec!["CREATE TABLE a (x int)".into(), "DROP TABLE b;".into()],
            warnings: vec!["cuidado".into()],
        };
        let mssql = dbine_drivers::find("sqlserver").unwrap();
        let text = script_file_text(mssql.as_ref(), &script, 0, false);
        assert!(text.contains("CREATE TABLE a (x int)\nGO\n"), "{text}");
        assert!(text.contains("DROP TABLE b;\nGO\n"), "{text}");
        assert!(text.starts_with("-- cuidado\n"), "{text}");
        let pg = dbine_drivers::find("postgres").unwrap();
        let text = script_file_text(pg.as_ref(), &script, 2, false);
        assert!(
            text.contains("CREATE TABLE a (x int);\n") && text.contains("DROP TABLE b;\n"),
            "{text}"
        );
        assert!(
            text.contains("2 objetos están solo en el destino"),
            "{text}"
        );
        assert!(!script_file_text(pg.as_ref(), &script, 2, true).contains("solo en el destino"));
    }

    #[tokio::test]
    async fn run_sync_refuses_read_only() {
        let dir = std::env::temp_dir().join(format!("dbine-runsync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ro.sqlite");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE t (a INTEGER);")
            .unwrap();
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        state
            .store
            .save_connection(&dbine_core::SavedConnection {
                id: "ro".into(),
                name: "solo lectura".into(),
                color: None,
                config: dbine_driver::ConnectionConfig {
                    driver: "sqlite".into(),
                    host: file.to_string_lossy().into_owned(),
                    read_only: true,
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        let r = run_sync(
            &state,
            "t",
            "ro",
            "",
            &["DROP TABLE t".into()],
            false,
            &|_| {},
        )
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        let e = r.err().expect("refused");
        assert!(e.to_string().contains("solo lectura"), "{e}");
        assert!(state.sessions.is_empty(), "no session opened");
    }

    #[test]
    fn production_sync_asks_first() {
        let pg = dbine_drivers::find("postgres").unwrap();
        let args = |confirm_production: bool, production: bool| RunArgs {
            connection_id: "c".into(),
            database: "d".into(),
            run_id: "r".into(),
            atomic: false,
            close_database: None,
            statements: vec![
                "CREATE TABLE t (id int)".into(),
                "DROP TABLE old".into(),
                "ALTER TABLE x ADD c int".into(),
            ],
            confirm_production,
            production,
        };
        let prod = vec!["Producción".to_string()];
        assert_eq!(
            production_gate(pg.as_ref(), &prod, &args(false, false)),
            Some(vec![
                SyncConfirmItem {
                    index: 0,
                    keyword: "CREATE".into(),
                    destructive: false
                },
                SyncConfirmItem {
                    index: 1,
                    keyword: "DROP".into(),
                    destructive: true
                },
                SyncConfirmItem {
                    index: 2,
                    keyword: "ALTER".into(),
                    destructive: false
                },
            ])
        );
        assert_eq!(
            production_gate(pg.as_ref(), &prod, &args(true, false)),
            None,
            "confirmed"
        );
        assert_eq!(
            production_gate(pg.as_ref(), &["dev".into()], &args(false, false)),
            None,
            "not production"
        );
        assert!(
            production_gate(pg.as_ref(), &[], &args(false, true)).is_some(),
            "a project environment's production"
        );
        // Older UIs send neither field: a production run still asks.
        let old: RunArgs = serde_json::from_value(serde_json::json!({
            "connection_id": "c", "database": "d", "statements": ["DROP TABLE t"], "run_id": "r"
        }))
        .unwrap();
        assert!(production_gate(pg.as_ref(), &prod, &old).is_some());
    }

    /// A saved connection's prod tag gates its sync, and the answer keeps
    /// the shape older UIs read when nothing needs confirming.
    #[tokio::test]
    async fn production_sync_gate_reads_the_saved_tags() {
        let dir = std::env::temp_dir().join(format!("dbine-p07-gate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("p.sqlite");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE t (id INTEGER)")
            .unwrap();
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        state
            .store
            .save_connection(&dbine_core::SavedConnection {
                id: "p".into(),
                name: "prod".into(),
                color: None,
                config: dbine_driver::ConnectionConfig {
                    driver: "sqlite".into(),
                    host: file.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec!["prod".into()],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        let conn = state.store.get_connection("p").unwrap().unwrap();
        let driver = crate::commands::schema::driver_of(&state, "p").unwrap();
        let args: RunArgs = serde_json::from_value(serde_json::json!({
            "connection_id": "p", "database": "main", "statements": ["DROP TABLE t"], "run_id": "r"
        }))
        .unwrap();
        let items = production_gate(driver.as_ref(), &conn.tags, &args).unwrap();
        assert_eq!(
            (items[0].keyword.as_str(), items[0].destructive),
            ("DROP", true)
        );
        let json = serde_json::to_value(RunResult {
            done: 0,
            failed: None,
            rolled_back: false,
            needs_confirmation: items,
        })
        .unwrap();
        assert_eq!(json["needs_confirmation"][0]["index"], 0);
        let ran = serde_json::to_value(RunResult {
            done: 1,
            failed: None,
            rolled_back: false,
            needs_confirmation: Vec::new(),
        })
        .unwrap();
        assert!(
            ran.get("needs_confirmation").is_none(),
            "older UIs read the same shape"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn types_come_after_the_ones_they_use() {
        let d = |n: &str, t: &str| (n.to_string(), t.to_string());
        let out = by_dependency(vec![
            d("t_comp", "CREATE TYPE t_comp AS (a d_pos, b estado)"),
            d("d_pos", "CREATE DOMAIN d_pos AS int CHECK (VALUE > 0)"),
            d("estado", "CREATE TYPE estado AS ENUM ('a')"),
        ]);
        assert_eq!(
            out.last().unwrap(),
            "CREATE TYPE t_comp AS (a d_pos, b estado)"
        );
    }

    #[test]
    fn finds_dependent_views() {
        assert!(mentions("SELECT id FROM clientes;", "clientes"));
        assert!(mentions("from \"public\".\"Clientes\" c", "clientes"));
        assert!(!mentions("FROM clientes_viejos", "clientes"));
        let t = |cols: &[(&str, &str)]| TableSchema {
            name: "clientes".into(),
            columns: cols
                .iter()
                .map(|(n, ty)| dbine_driver::ColumnDef {
                    name: (*n).into(),
                    data_type: (*ty).into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let view = |name: &str, def: &str| CodeObject {
            kind: "view".into(),
            schema: None,
            name: name.into(),
            definition: def.into(),
        };
        let views = vec![
            view("v1", "SELECT nombre FROM clientes"),
            view("v2", "SELECT 1 FROM pedidos"),
        ];
        let alter = vec![TableChange::Alter {
            old: t(&[("nombre", "varchar(5)")]),
            new: t(&[("nombre", "varchar(10)")]),
        }];
        let got = dependent_views(&alter, &[], &views);
        assert!(
            matches!(got.as_slice(), [ObjectChange::Replace { object }] if object.name == "v1")
        );
        // Adding a column doesn't touch the views.
        let add = vec![TableChange::Alter {
            old: t(&[("nombre", "text")]),
            new: t(&[("nombre", "text"), ("x", "int")]),
        }];
        assert!(dependent_views(&add, &[], &views).is_empty());
        let drop = vec![TableChange::Drop { table: t(&[]) }];
        assert!(matches!(
            dependent_views(&drop, &[], &views).as_slice(),
            [ObjectChange::Drop { .. }]
        ));
    }

    #[test]
    fn warns_about_views_on_dropped_columns() {
        let t = |cols: &[&str]| TableSchema {
            name: "clientes".into(),
            columns: cols
                .iter()
                .map(|n| dbine_driver::ColumnDef {
                    name: (*n).into(),
                    data_type: "int".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let alter = vec![TableChange::Alter {
            old: t(&["id", "saldo"]),
            new: t(&["id"]),
        }];
        let views = vec![
            CodeObject {
                kind: "view".into(),
                schema: None,
                name: "v_saldo".into(),
                definition: "SELECT id, saldo FROM clientes".into(),
            },
            CodeObject {
                kind: "view".into(),
                schema: None,
                name: "v_id".into(),
                definition: "SELECT id FROM clientes".into(),
            },
        ];
        let extra = dependent_views(&alter, &[], &views);
        assert_eq!(extra.len(), 2);
        let w = views_on_dropped_columns(&alter, &extra);
        assert_eq!(w.len(), 1);
        assert!(
            w[0].contains("«v_saldo»") && w[0].contains("clientes.saldo"),
            "{w:?}"
        );
    }

    #[test]
    fn rebuilt_tables_get_their_triggers_back() {
        let t = |cols: &[&str]| TableSchema {
            name: "hijo".into(),
            columns: cols
                .iter()
                .map(|n| dbine_driver::ColumnDef {
                    name: (*n).into(),
                    data_type: "int".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let alter = vec![TableChange::Alter {
            old: t(&["id", "x"]),
            new: t(&["id"]),
        }];
        let rebuild = vec!["CREATE TABLE \"hijo__dbine_new\" (id int);\nDROP TABLE \"hijo\";\nALTER TABLE \"hijo__dbine_new\" RENAME TO \"hijo\";".to_string()];
        let trig = |name: &str, table: &str| CodeObject {
            kind: "trigger".into(),
            schema: None,
            name: name.into(),
            definition: format!(
                "CREATE TRIGGER {name} AFTER INSERT ON \"{table}\" BEGIN SELECT 1; END"
            ),
        };
        let side = vec![
            trig("tg_hijo", "hijo"),
            trig("tg_otro", "otro"),
            trig("tg_ido", "hijo"),
        ];
        // The one the user drops stays dropped.
        let objects = vec![ObjectChange::Drop {
            object: side[2].clone(),
        }];
        let got = rebuilt_triggers(&alter, &rebuild, &objects, &side);
        assert_eq!(
            got.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
            ["tg_hijo"]
        );
        // An ALTER in place drops no trigger.
        assert!(rebuilt_triggers(
            &alter,
            &["ALTER TABLE \"hijo\" DROP COLUMN \"x\";".to_string()],
            &[],
            &side
        )
        .is_empty());
        // Nor does a table whose name only ends like it.
        let mut other = t(&["id"]);
        other.name = "ijo".into();
        let alter = vec![TableChange::Alter {
            old: t(&["id", "x"]),
            new: other,
        }];
        assert!(rebuilt_triggers(&alter, &rebuild, &[], &side).is_empty());
    }

    fn obj(kind: &str, name: &str, def: &str) -> CodeObject {
        CodeObject {
            kind: kind.into(),
            schema: Some("public".into()),
            name: name.into(),
            definition: def.into(),
        }
    }

    fn drop(o: CodeObject) -> ObjectChange {
        ObjectChange::Drop { object: o }
    }

    #[test]
    fn reads_trigger_tables() {
        assert_eq!(
            pg::trigger_tables(
                "CREATE TRIGGER tg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION f()"
            ),
            vec![("t".to_string(), false)]
        );
        // UPDATE OF columns, a quoted and qualified table, a constraint trigger.
        let def = "CREATE CONSTRAINT TRIGGER \"Tg\" AFTER UPDATE OF a, \"on\" ON \"Sch\".\"My T\" FROM other DEFERRABLE FOR EACH ROW EXECUTE FUNCTION f()\n\nCREATE TRIGGER \"Tg\" INSTEAD OF INSERT ON v2 FOR EACH ROW EXECUTE FUNCTION g()";
        assert_eq!(
            pg::trigger_tables(def),
            vec![
                ("\"Sch\".\"My T\"".to_string(), true),
                ("v2".to_string(), false)
            ]
        );
        assert!(pg::trigger_tables("CREATE VIEW v AS SELECT 1").is_empty());
    }

    #[test]
    fn reads_function_signatures() {
        let def = "CREATE OR REPLACE FUNCTION public.f(a integer, b numeric(10,2) DEFAULT 1.5, c text DEFAULT 'x, (y'::text)\n RETURNS integer\n LANGUAGE sql\nAS $function$ CREATE FUNCTION nope(x int) $function$\n\n\
                   CREATE OR REPLACE FUNCTION public.f()\n RETURNS integer\n LANGUAGE plpgsql\nAS $$ begin return 1; end $$\n\n\
                   CREATE OR REPLACE PROCEDURE public.\"F x\"(INOUT n integer = 0)\n LANGUAGE sql\nAS $p$ select 1 $p$";
        assert_eq!(
            pg::signatures(def),
            vec![
                (
                    "FUNCTION",
                    "public.f(a integer, b numeric(10,2), c text)".to_string()
                ),
                ("FUNCTION", "public.f()".to_string()),
                ("PROCEDURE", "public.\"F x\"(INOUT n integer)".to_string()),
            ]
        );
    }

    #[test]
    fn postgres_drops_triggers_on_their_table() {
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let tg = obj(
            "trigger",
            "tg",
            "CREATE TRIGGER tg BEFORE INSERT ON t FOR EACH ROW EXECUTE FUNCTION audit()",
        );
        let f = obj("function", "audit", "CREATE OR REPLACE FUNCTION public.audit()\n RETURNS trigger\nAS $$ begin return new; end $$");
        // The function first in the list: the trigger that calls it still goes first.
        let s = plan(pg, &[], &[drop(f), drop(tg.clone()), drop(tg)]).unwrap();
        assert_eq!(
            s.statements,
            vec![
                "DROP TRIGGER IF EXISTS \"tg\" ON \"public\".t;",
                "DROP FUNCTION IF EXISTS \"public\".\"audit\";"
            ]
        );
        assert!(
            s.warnings
                .iter()
                .any(|w| w.contains("el trigger «tg»") && w.contains("la función «audit»")),
            "{:?}",
            s.warnings
        );
        // Other engines: by name.
        let my = dbine_drivers::find("mysql").unwrap().as_ref();
        let s = plan(
            my,
            &[],
            &[drop(obj(
                "trigger",
                "tg",
                "CREATE TRIGGER tg BEFORE INSERT ON t FOR EACH ROW SET NEW.a = 1",
            ))],
        )
        .unwrap();
        assert_eq!(s.statements, vec!["DROP TRIGGER IF EXISTS `public`.`tg`;"]);
    }

    #[test]
    fn postgres_drops_overloads_one_by_one() {
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let def = "CREATE OR REPLACE FUNCTION public.f(a integer)\n RETURNS int\nAS $$ select 1 $$\n\nCREATE OR REPLACE FUNCTION public.f(a text)\n RETURNS int\nAS $$ select 2 $$";
        let s = plan(pg, &[], &[drop(obj("function", "f", def))]).unwrap();
        assert_eq!(
            s.statements,
            vec![
                "DROP FUNCTION IF EXISTS public.f(a integer);",
                "DROP FUNCTION IF EXISTS public.f(a text);"
            ]
        );
        // A single one (or a replace) keeps the plain DROP.
        let one = "CREATE OR REPLACE FUNCTION public.g(a integer)\n RETURNS int\nAS $$ select 1 $$";
        let s = plan(pg, &[], &[drop(obj("function", "g", one))]).unwrap();
        assert_eq!(
            s.statements,
            vec!["DROP FUNCTION IF EXISTS \"public\".\"g\";"]
        );
        // Replaced (a rename's rewritten dependent): one by one too.
        let s = plan(
            pg,
            &[],
            &[ObjectChange::Replace {
                object: obj("function", "f", def),
            }],
        )
        .unwrap();
        assert_eq!(
            &s.statements[..2],
            [
                "DROP FUNCTION IF EXISTS public.f(a integer);",
                "DROP FUNCTION IF EXISTS public.f(a text);"
            ]
        );
        assert_eq!(s.statements.len(), 3, "{:?}", s.statements);
    }

    #[test]
    fn drop_order_and_placement() {
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        let v1 = obj("view", "v1", "SELECT 1 AS a");
        let v2 = obj("view", "v2", "SELECT a FROM v1");
        let seq = obj("sequence", "s1", "CREATE SEQUENCE s1");
        let t = TableSchema {
            schema: Some("public".into()),
            name: "t".into(),
            ..Default::default()
        };
        let s = plan(
            pg,
            &[TableChange::Drop { table: t }],
            &[drop(seq), drop(v1), drop(v2)],
        )
        .unwrap();
        let at = |p: &str| {
            s.statements
                .iter()
                .position(|x| x.contains(p))
                .unwrap_or_else(|| panic!("{p}: {:?}", s.statements))
        };
        // The view over the other goes first; a sequence only dropped goes after the tables.
        assert!(at("\"v2\"") < at("\"v1\""));
        assert!(at("\"v1\"") < at("DROP TABLE"));
        assert!(at("DROP TABLE") < at("SEQUENCE"));
        // Creates the other way round.
        let s = plan(
            pg,
            &[],
            &[
                ObjectChange::Create {
                    object: obj("view", "v2", "CREATE VIEW v2 AS SELECT a FROM v1"),
                },
                ObjectChange::Create {
                    object: obj("view", "v1", "CREATE VIEW v1 AS SELECT 1 AS a"),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "CREATE VIEW v1 AS SELECT 1 AS a",
                "CREATE VIEW v2 AS SELECT a FROM v1"
            ]
        );
        assert!(s.warnings.is_empty());
    }

    #[test]
    fn dependency_order_keeps_unrelated_and_breaks_cycles() {
        let items = [
            ("a", "x"),
            ("b", "uses c"),
            ("c", "y"),
            ("d", "uses e"),
            ("e", "uses d"),
        ];
        assert_eq!(dependency_order(&items, false), vec![0, 2, 1, 3, 4]);
        assert_eq!(dependency_order(&items, true), vec![0, 1, 2, 3, 4]);
        // Names that aren't one word still count.
        assert_eq!(
            dependency_order(&[("x", "FROM \"my v\""), ("my v", "")], false),
            vec![1, 0]
        );
        let many: Vec<(String, String)> = (0..3000)
            .map(|i| (format!("o{i}"), format!("select * from o{}", i + 1)))
            .collect();
        let refs: Vec<(&str, &str)> = many.iter().map(|(n, d)| (n.as_str(), d.as_str())).collect();
        assert_eq!(dependency_order(&refs, false)[0], 2999);
    }

    /// A search index of Redis, Valkey or Dragonfly, as the driver
    /// describes it (`Session::database_schema`).
    fn search_index(name: &str, algorithm: &str, metric: &str) -> TableSchema {
        serde_json::from_value(serde_json::json!({
            "kind": "index",
            "name": name,
            "columns": [
                {"name": "title", "data_type": "TEXT", "nullable": true},
                {"name": "emb", "data_type": "VECTOR(3, FLOAT32)", "nullable": true}
            ],
            "indexes": [{
                "name": "emb", "columns": ["emb"], "kind": algorithm,
                "vector": {"algorithm": algorithm, "metric": metric}
            }],
            "options": {"on": "HASH", "prefix": "doc:"}
        }))
        .unwrap()
    }

    /// Schema sync is asked per kind of the objects it changes: Redis,
    /// Valkey and Dragonfly apply their search indexes' changes (made
    /// again), though not their keys' (data, with no schema), and their
    /// `supports_schema_sync` stays off; the other engines answer as
    /// before.
    #[test]
    fn schema_sync_is_planned_per_kind() {
        for id in ["redis", "valkey", "dragonfly"] {
            let d = dbine_drivers::find(id).unwrap().as_ref();
            assert!(!d.supports_schema_sync(), "{id}");
            assert!(d.supports_schema_sync_for(kinds::INDEX), "{id}");
            assert!(!d.supports_schema_sync_for(kinds::KEY), "{id}");
            let (old, new) = (
                search_index("docs", "flat", "l2"),
                search_index("docs", "hnsw", "cosine"),
            );
            let s = plan(
                d,
                &[TableChange::Alter {
                    old: old.clone(),
                    new: new.clone(),
                }],
                &[],
            )
            .unwrap();
            assert_eq!(s.statements.len(), 2, "{id}: {s:?}");
            assert_eq!(s.statements[0], "FT.DROPINDEX docs");
            assert!(
                s.statements[1].starts_with("FT.CREATE docs ON HASH PREFIX 1 doc: SCHEMA")
                    && s.statements[1].contains("emb VECTOR HNSW")
                    && s.statements[1].contains("DISTANCE_METRIC COSINE"),
                "{id}: {s:?}"
            );
            assert!(plan(d, &[TableChange::Create { table: new.clone() }], &[]).is_ok());
            // A key among the changes: the engine takes none of them.
            let mut key = new.clone();
            key.kind = kinds::KEY.into();
            for changes in [
                vec![TableChange::Create { table: key.clone() }],
                vec![
                    TableChange::Drop { table: old.clone() },
                    TableChange::Create { table: key.clone() },
                ],
                vec![TableChange::Alter {
                    old: key.clone(),
                    new: new.clone(),
                }],
            ] {
                let e = plan(d, &changes, &[]).unwrap_err().to_string();
                assert!(e.contains("no aplica cambios de esquema"), "{id}: {e}");
            }
            // Nothing of its tables: only the code objects (none here).
            assert!(plan(d, &[], &[]).unwrap().statements.is_empty());
        }
        // Engines whose kinds all answer alike, as before.
        let pg = dbine_drivers::find("postgres").unwrap().as_ref();
        assert!(pg.supports_schema_sync_for(kinds::TABLE));
        assert_eq!(dbine_driver::schema_sync_kinds(pg), None);
        let etcd = dbine_drivers::find("etcd").unwrap().as_ref();
        assert!(!etcd.supports_schema_sync_for(kinds::KEY));
        let e = plan(
            etcd,
            &[TableChange::Create {
                table: search_index("x", "hnsw", "cosine"),
            }],
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("no aplica cambios de esquema"), "{e}");
    }

    /// Schema compare between two databases of Redis-family servers whose
    /// search index differs in its vector settings: it finds the index
    /// changed, plans the sync (the index made again, with the other
    /// side's settings) and applies it statement by statement, as
    /// `schema_sync_run` does; then both sides compare equal and the
    /// document stays. Valkey's database 0 → its database 1 (valkey-search
    /// has indexes in any database), and the same index into Redis 8.
    /// Everything it creates goes at the end, passed or not.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs dbine-test-valkey-bundle and dbine-test-redis8"]
    async fn redis_family_index_sync_live() {
        use crate::commands::vector_live_tests::{exec, first, open, text};
        use dbine_schema::compare::{compare, Status};
        use futures_util::FutureExt;
        let at = |driver: &str, env: &str, default: &str, db: &str| {
            let url = std::env::var(env).unwrap_or_else(|_| default.into());
            let rest = url.trim_start_matches("redis://").trim_end_matches('/');
            let (host, port) = rest.rsplit_once(':').unwrap_or((rest, "6379"));
            dbine_driver::ConnectionConfig {
                driver: driver.into(),
                host: host.into(),
                port: port.parse().unwrap(),
                database: db.into(),
                ..Default::default()
            }
        };
        let valkey = |db: &str| {
            at(
                "valkey",
                "DBINE_TEST_VALKEY_SEARCH_URL",
                "127.0.0.1:27204",
                db,
            )
        };
        let redis8 = at("redis", "DBINE_TEST_REDIS8_URL", "127.0.0.1:27203", "db0");
        let sides = [valkey("db0"), valkey("db1"), redis8.clone()];
        let pid = std::process::id();
        let name = format!("dbine_sync_ix_{pid}");
        let prefix = format!("dbine:sync:{pid}:");
        let doc = format!("{prefix}1");
        let cleanup = || {
            let (sides, name, doc) = (sides.clone(), name.clone(), doc.clone());
            async move {
                for cfg in &sides {
                    let mut s = open(cfg).await?;
                    // Not there (dropped, or never made): fine.
                    let _ = exec(s.as_mut(), &format!("FT.DROPINDEX {name}")).await;
                    exec(s.as_mut(), &format!("DEL {doc}")).await?;
                }
                Ok::<(), String>(())
            }
        };
        cleanup().await.expect("clean up before");
        let body = std::panic::AssertUnwindSafe(async {
            let create = |algorithm: &str, metric: &str| {
                format!("FT.CREATE {name} ON HASH PREFIX 1 {prefix} SCHEMA title TEXT emb VECTOR {algorithm} 6 TYPE FLOAT32 DIM 3 DISTANCE_METRIC {metric}")
            };
            let index_of = |cfg: dbine_driver::ConnectionConfig| {
                let name = name.clone();
                async move {
                    let mut s = open(&cfg).await.unwrap();
                    s.database_schema()
                        .await
                        .unwrap()
                        .into_iter()
                        .find(|t| t.name == name)
                        .expect("the index")
                }
            };
            let model = |driver: &str, t: &TableSchema| DbModel {
                driver: driver.into(),
                tables: vec![t.clone()],
                objects: vec![],
                scope: None,
            };
            let run = |cfg: dbine_driver::ConnectionConfig, statements: Vec<String>| async move {
                let mut s = open(&cfg).await.unwrap();
                for st in &statements {
                    exec(s.as_mut(), st).await.unwrap();
                }
            };
            for (cfg, algorithm, metric) in [
                (&sides[0], "HNSW", "COSINE"),
                (&sides[1], "FLAT", "L2"),
                (&sides[2], "FLAT", "L2"),
            ] {
                let mut s = open(cfg).await.unwrap();
                exec(s.as_mut(), &create(algorithm, metric)).await.unwrap();
            }
            let mut s = open(&sides[1]).await.unwrap();
            exec(
                s.as_mut(),
                &format!("HSET {doc} title uno emb \"\\x00\\x00\\x80\\x3f\\x00\\x00\\x00\\x00\\x00\\x00\\x00\\x00\""),
            )
            .await
            .unwrap();
            std::mem::drop(s);

            // Valkey's database 0 → its database 1.
            let left = index_of(sides[0].clone()).await;
            let right = index_of(sides[1].clone()).await;
            let o = CompareOptions::default();
            let r = compare(&model("valkey", &left), &model("valkey", &right), &o);
            assert_eq!(r.tables[0].status, Status::Changed, "{r:?}");
            let valkey_d = dbine_drivers::find("valkey").unwrap().as_ref();
            let changes = [TableChange::Alter {
                old: right.clone(),
                new: left.clone(),
            }];
            let script = plan(valkey_d, &changes, &[]).unwrap();
            assert_eq!(script.statements[0], format!("FT.DROPINDEX {name}"));
            assert!(
                script.statements[1].contains("HNSW") && script.statements[1].contains("COSINE"),
                "{script:?}"
            );
            run(sides[1].clone(), script.statements).await;
            let right = index_of(sides[1].clone()).await;
            let r = compare(&model("valkey", &left), &model("valkey", &right), &o);
            assert_eq!(r.tables[0].status, Status::Equal, "{r:?}\n{right:#?}");
            // The document stays, indexed again.
            let mut s = open(&sides[1]).await.unwrap();
            let out = first(exec(s.as_mut(), &format!("EXISTS {doc}")).await.unwrap());
            assert_eq!(text(&out.rows[0][0]), "1");
            std::mem::drop(s);

            // The same index into Redis 8, which has it with other settings.
            let redis_d = dbine_drivers::find("redis").unwrap().as_ref();
            let before = index_of(redis8.clone()).await;
            let r = compare(&model("valkey", &left), &model("redis", &before), &o);
            assert_eq!(r.tables[0].status, Status::Changed, "{r:?}");
            let script = plan(
                redis_d,
                &[TableChange::Alter {
                    old: before,
                    new: left.clone(),
                }],
                &[],
            )
            .unwrap();
            run(redis8.clone(), script.statements).await;
            let after = index_of(redis8.clone()).await;
            let v = after.indexes[0].vector.as_ref().unwrap();
            assert_eq!(
                (v.algorithm.as_deref(), v.metric.as_deref()),
                (Some("hnsw"), Some("cosine")),
                "{after:#?}"
            );
            assert_eq!(after.options.get("prefix"), Some(&prefix));
            // Each server reports its own defaults (valkey-search its
            // capacity, Redis 8 its HNSW settings): read without them, the
            // two compare equal after the sync.
            let r = compare(&model("valkey", &left), &model("redis", &after), &o);
            assert_eq!(r.tables[0].status, Status::Equal, "{r:?}\n{after:#?}");
        })
        .catch_unwind()
        .await;
        let cleaned = cleanup().await;
        if let Err(e) = body {
            std::panic::resume_unwind(e);
        }
        cleaned.expect("clean up at the end");
    }
}
