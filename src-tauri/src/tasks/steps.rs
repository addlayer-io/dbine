//! The step kinds. Each reads its config (JSON), does its work with the
//! same code the app uses for it, and returns what it did. Nothing here
//! records rows or secrets: summaries carry counts, files and messages.

use super::{Ctx, StepDone, Target, SCRIPT_MAX_ROWS};
use crate::commands::compare::{self, LoadArgs, ObjectChange};
use crate::commands::compare_sources::{self, SideSpec, SnapshotSaveArgs, SnapshotSource};
use crate::error::{CommandError, CommandResult};
use dbine_core::export::{ExportOptions, Exporter, Format, SourceStrings};
use dbine_core::tasks::{expand, kinds, Step};
use dbine_driver::{BackupAction, ObjectRef, QueryOutcome, RowSinkRef, TableChange};
use dbine_schema::compare::{CompareOptions, Status};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

type Vars = BTreeMap<String, String>;

/// `notebook`: a "Run notebook" step's notebook, as [`super::run_task`]
/// read it to check the approval (the step runs that copy).
pub(super) async fn run(
    ctx: &Ctx<'_>,
    step: &Step,
    vars: &Vars,
    notebook: Option<CommandResult<crate::notebook::Notebook>>,
) -> CommandResult<StepDone> {
    match step.kind.as_str() {
        kinds::RUN_SCRIPT => run_script(ctx, step, vars).await,
        kinds::EXPORT => export(ctx, step, vars).await,
        kinds::COMPARE_SCHEMAS => compare_schemas(ctx, step, vars).await,
        kinds::SAVE_SNAPSHOT => save_snapshot_step(ctx, step, vars).await,
        kinds::BACKUP => backup(ctx, step, vars).await,
        kinds::DOCUMENT => document(ctx, step, vars).await,
        kinds::SEND_MAIL => super::mail::step(ctx.state, step, vars).await,
        kinds::SEND_MESSAGE => super::message::step(ctx.task, step, vars).await,
        kinds::RUN_NOTEBOOK => run_notebook(ctx, step, vars, notebook).await,
        kinds::AI_AGENT => super::agent::step(ctx, step, vars).await,
        other => Err(CommandError::BadRequest(format!(
            "esta versión de DBine no sabe ejecutar pasos «{other}»"
        ))),
    }
}

pub(super) fn config<T: for<'de> Deserialize<'de>>(step: &Step) -> CommandResult<T> {
    serde_json::from_value(step.config.clone()).map_err(|e| {
        CommandError::BadRequest(format!("la configuración del paso no es válida: {e}"))
    })
}

fn need_connection(t: &Target) -> CommandResult<()> {
    if t.connection_id.is_empty() {
        return Err(CommandError::BadRequest("el paso no tiene conexión".into()));
    }
    Ok(())
}

/// `folder/name` with the variables expanded, the folder created and the
/// name made safe for every OS.
pub(super) fn out_path(folder: &str, name: &str, ext: &str, vars: &Vars) -> CommandResult<PathBuf> {
    let vars = &super::without_db_text(vars);
    let folder = expand(folder.trim(), vars);
    if folder.is_empty() {
        return Err(CommandError::BadRequest(
            "el paso no tiene carpeta de destino".into(),
        ));
    }
    let dir = PathBuf::from(folder);
    std::fs::create_dir_all(&dir).map_err(|e| {
        CommandError::BadRequest(format!(
            "no se pudo crear la carpeta {}: {e}",
            dir.display()
        ))
    })?;
    let name = expand(
        if name.trim().is_empty() {
            "{task}-{datetime}"
        } else {
            name.trim()
        },
        vars,
    );
    let mut safe: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let dotted = format!(".{ext}");
    if !safe.to_lowercase().ends_with(&dotted) {
        safe.push_str(&dotted);
    }
    Ok(dir.join(safe))
}

fn shown(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// -- run a script ------------------------------------------------------------

#[derive(Deserialize)]
struct ScriptConfig {
    #[serde(flatten)]
    target: Target,
    sql: String,
    #[serde(default)]
    continue_on_error: Option<bool>,
}

async fn run_script(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let c: ScriptConfig = config(step)?;
    need_connection(&c.target)?;
    let sql = expand(&c.sql, &super::without_db_text(vars));
    if sql.trim().is_empty() {
        return Err(CommandError::BadRequest("el script está vacío".into()));
    }
    let key = format!("{}:{}", ctx.run_key, step.id);
    let out = crate::commands::query::run_unattended(
        ctx.state,
        &key,
        &c.target.connection_id,
        &c.target.database,
        &sql,
        c.continue_on_error,
        SCRIPT_MAX_ROWS,
    )
    .await?;
    let affected: u64 = out.results.iter().filter_map(|r| r.rows_affected).sum();
    let statements = out.results.len() as u64;
    let mut done = StepDone::default();
    done.outputs
        .insert("statements".into(), statements.to_string());
    done.outputs.insert("affected".into(), affected.to_string());
    done.outputs
        .insert("errors".into(), out.errors.len().to_string());
    // Server messages (PRINT, notices) and errors: no result rows.
    done.messages = out
        .log
        .iter()
        .map(|m| m.text.clone())
        .chain(out.errors.iter().map(error_line))
        .take(200)
        .collect();
    if let Some(first) = out.errors.first() {
        return Err(CommandError::Sql(format!(
            "{} ({} en total)",
            error_line(first),
            plural(out.errors.len() as u64, "error", "errores")
        )));
    }
    done.summary = format!(
        "{}; {} afectadas.",
        plural(statements, "resultado", "resultados"),
        plural(affected, "fila", "filas")
    );
    Ok(done)
}

fn error_line(e: &dbine_driver::ScriptError) -> String {
    match e.line {
        Some(l) => format!("línea {l}: {}", e.message),
        None => e.message.clone(),
    }
}

// -- export to a file --------------------------------------------------------

#[derive(Deserialize)]
struct ExportConfig {
    #[serde(flatten)]
    target: Target,
    sql: String,
    folder: String,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    result_index: usize,
    /// `format`, `header`, `delimiter`… as the export dialog has them.
    #[serde(default)]
    options: Value,
}

fn extension(f: Format) -> &'static str {
    match f {
        Format::Json => "json",
        Format::JsonLines => "jsonl",
        Format::Sql => "sql",
        Format::Csv | Format::CsvSemicolon | Format::CsvExcel => "csv",
        Format::Tsv => "tsv",
        Format::Xlsx => "xlsx",
        Format::Xml => "xml",
    }
}

async fn export(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let c: ExportConfig = config(step)?;
    need_connection(&c.target)?;
    let sql = expand(&c.sql, &super::without_db_text(vars));
    if sql.trim().is_empty() {
        return Err(CommandError::BadRequest("la consulta está vacía".into()));
    }
    let mut options: ExportOptions = if c.options.is_null() {
        ExportOptions::default()
    } else {
        serde_json::from_value(c.options.clone()).map_err(|e| {
            CommandError::BadRequest(format!("opciones de exportación no válidas: {e}"))
        })?
    };
    // String literals of an SQL export follow the source engine.
    options.source = crate::commands::schema::driver_of(ctx.state, &c.target.connection_id)
        .map_or(SourceStrings::Unknown, |d| SourceStrings::of(d.as_ref()));
    let path = out_path(&c.folder, &c.file_name, extension(options.format), vars)?;
    let key = format!("{}:{}", ctx.run_key, step.id);
    // Reading only, whatever the connection says.
    let entry = ctx
        .state
        .dedicated_session(&key, &c.target.connection_id, &c.target.database, true)
        .await?;
    let exporter = Arc::new(Mutex::new(Exporter::new(&path, c.result_index, options)));
    let mut out = QueryOutcome {
        sink: Some(RowSinkRef(exporter.clone())),
        ..Default::default()
    };
    let finished = {
        let mut s = entry.session.lock().await;
        tokio::select! {
            r = dbine_driver::whole_values(true, s.execute(&sql, usize::MAX, &mut out)) => Some(r),
            _ = entry.cancel.notified() => None,
        }
    };
    ctx.state.sessions.remove(&key);
    out.sink = None;
    let failure = match finished {
        None => Some("Exportación cancelada.".to_string()),
        Some(Err(e)) => Some(e.to_string()),
        Some(Ok(())) => out
            .sink_error
            .clone()
            .map(|e| format!("no se pudo escribir el archivo: {e}"))
            .or_else(|| {
                (out.results.len() <= c.result_index)
                    .then(|| "la consulta no devolvió ese resultado".to_string())
            })
            .or_else(|| {
                out.results[c.result_index]
                    .columns
                    .is_empty()
                    .then(|| "ese resultado no tiene filas para exportar".to_string())
            }),
    };
    let rows = exporter
        .lock()
        .map_err(|_| CommandError::Internal("exportador".into()))?
        .finish();
    if let Some(msg) = failure {
        let _ = std::fs::remove_file(&path);
        return Err(CommandError::Sql(msg));
    }
    let rows =
        rows.map_err(|e| CommandError::Internal(format!("no se pudo cerrar el archivo: {e}")))?;
    let mut done = StepDone {
        summary: format!(
            "{} exportadas a {}",
            plural(rows, "fila", "filas"),
            shown(&path)
        ),
        ..Default::default()
    };
    done.outputs.insert("file".into(), shown(&path));
    done.outputs.insert("rows".into(), rows.to_string());
    Ok(done)
}

// -- compare schemas ---------------------------------------------------------

#[derive(Deserialize)]
struct Side {
    connection_id: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    schemas: Vec<String>,
}

/// The compare step's expected side: a snapshot, a scripts folder or either
/// at a git revision (`{ "type": … }`), or a live database in the shape it
/// always had (no `type`), which older versions still read.
#[derive(Deserialize)]
#[serde(untagged)]
enum SourceSide {
    Spec(SideSpec),
    Live(Side),
}

impl SourceSide {
    /// The side to load: a snapshot's or folder's path takes the task's
    /// variables (`{date}`…).
    fn spec(self, vars: &Vars) -> SideSpec {
        // As `out_path`: what a database wrote (`{results}`, an agent's
        // answer) never picks the file that's read.
        let vars = &super::without_db_text(vars);
        match self {
            SourceSide::Live(s) => SideSpec::Live {
                connection_id: s.connection_id,
                database: s.database,
                schemas: s.schemas,
            },
            SourceSide::Spec(SideSpec::Snapshot { path }) => SideSpec::Snapshot {
                path: expand(&path, vars),
            },
            SourceSide::Spec(SideSpec::Folder { path }) => SideSpec::Folder {
                path: expand(&path, vars),
            },
            SourceSide::Spec(other) => other,
        }
    }
}

#[derive(Deserialize)]
struct CompareConfig {
    /// The reference: the script makes `target` like it.
    source: SourceSide,
    target: Side,
    #[serde(default)]
    options: CompareOptions,
    /// The script also drops what only the target has.
    #[serde(default)]
    include_drops: bool,
    folder: String,
    #[serde(default)]
    file_name: String,
}

async fn compare_schemas(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let c: CompareConfig = config(step)?;
    let source = c.source.spec(vars);
    let named = match &source {
        SideSpec::Live { connection_id, .. } => !connection_id.is_empty(),
        SideSpec::Snapshot { path } | SideSpec::Folder { path } => !path.trim().is_empty(),
        SideSpec::Git {
            project_id, path, ..
        } => !project_id.is_empty() && !path.trim().is_empty(),
    };
    if !named || c.target.connection_id.is_empty() {
        return Err(CommandError::BadRequest(
            "el paso necesita las dos bases".into(),
        ));
    }
    let load = |s: &Side| LoadArgs {
        connection_id: s.connection_id.clone(),
        database: s.database.clone(),
        schemas: s.schemas.clone(),
    };
    let left = compare_sources::load_side(ctx.state, &source).await?;
    let right = compare::load_model(ctx.state, load(&c.target)).await?;
    let result = dbine_schema::compare::compare(&left.model, &right.model, &c.options);

    // The target's schema for what's carried over when pairing ignores it.
    let target_schema = right
        .model
        .tables
        .iter()
        .find_map(|t| t.schema.clone())
        .or_else(|| c.target.schemas.first().cloned());
    let retarget = |mut t: dbine_driver::TableSchema, like: Option<&dbine_driver::TableSchema>| {
        if c.options.ignore_schema {
            t.schema = like.map_or(target_schema.clone(), |l| l.schema.clone());
        }
        t
    };
    let mut tables = Vec::new();
    let mut only_target = 0u64;
    for d in &result.tables {
        let l = d.left.and_then(|i| left.model.tables.get(i));
        let r = d.right.and_then(|i| right.model.tables.get(i));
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
                if c.include_drops {
                    tables.push(TableChange::Drop { table: r.clone() });
                }
            }
            _ => {}
        }
    }
    let mut objects = Vec::new();
    for d in &result.objects {
        let l = d.left.and_then(|i| left.model.objects.get(i));
        let r = d.right.and_then(|i| right.model.objects.get(i));
        let carried = |o: &dbine_schema::compare::CodeObject,
                       like: Option<&dbine_schema::compare::CodeObject>| {
            let mut o = o.clone();
            if c.options.ignore_schema {
                o.schema = like.map_or(target_schema.clone(), |l| l.schema.clone());
            }
            o
        };
        match (d.status, l, r) {
            (Status::Changed, Some(l), Some(r)) => objects.push(ObjectChange::Replace {
                object: carried(l, Some(r)),
            }),
            (Status::OnlyLeft, Some(l), _) => objects.push(ObjectChange::Create {
                object: carried(l, None),
            }),
            (Status::OnlyRight, _, Some(r)) => {
                only_target += 1;
                if c.include_drops {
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
    let mut done = StepDone::default();
    done.outputs
        .insert("differences".into(), differences.to_string());
    // A git side: the commit it was compared at, whole.
    if let Some(commit) = left.origin.commit.as_ref() {
        done.outputs.insert("source_commit".into(), commit.clone());
    }
    // The folder's hand-edited or missing scripts come first.
    done.messages = left
        .warnings
        .iter()
        .chain(&right.warnings)
        .cloned()
        .collect();
    let names = |s: &Side| {
        if s.database.is_empty() {
            s.connection_id.clone()
        } else {
            s.database.clone()
        }
    };
    let source_name = match &source {
        SideSpec::Live {
            connection_id,
            database,
            ..
        } => {
            if database.is_empty() {
                connection_id.clone()
            } else {
                database.clone()
            }
        }
        // `proyecto@abc1234:db/model.dbine-schema.json`, the file's name.
        _ => left.origin.label.clone(),
    };
    if differences == 0 {
        done.summary = "Las bases tienen el mismo esquema.".into();
        return Ok(done);
    }
    let views = right
        .model
        .objects
        .iter()
        .filter(|o| o.kind == dbine_driver::kinds::VIEW)
        .cloned()
        .collect();
    let script = compare::sync_script(
        ctx.state,
        compare::ScriptArgs {
            connection_id: c.target.connection_id.clone(),
            tables,
            objects,
            views,
        },
    )?;
    let driver = crate::commands::schema::driver_of(ctx.state, &c.target.connection_id)?;
    let sep = driver.script_separator();
    let mut body = String::new();
    for w in &script.warnings {
        body.push_str(&format!(
            "-- {}\n",
            crate::commands::scripts::comment_text(w)
        ));
    }
    if !c.include_drops && only_target > 0 {
        body.push_str(&format!(
            "-- {} solo en el destino: no se borran (opción «Incluir borrados»).\n",
            plural(only_target, "objeto está", "objetos están")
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
    let path = out_path(&c.folder, &c.file_name, "sql", vars)?;
    std::fs::write(&path, body).map_err(|e| {
        CommandError::Internal(format!("no se pudo escribir {}: {e}", path.display()))
    })?;
    let alert = format!(
        "«{}» y «{}» difieren en {}.",
        source_name,
        names(&c.target),
        plural(differences as u64, "objeto", "objetos")
    );
    done.summary = format!("{alert} Script de sincronización: {}", shown(&path));
    done.alert = Some(alert);
    done.outputs.insert("file".into(), shown(&path));
    Ok(done)
}

// -- save a schema snapshot ----------------------------------------------------

#[derive(Deserialize)]
struct SnapshotStepConfig {
    connection_id: String,
    #[serde(default)]
    database: String,
    #[serde(default)]
    schemas: Vec<String>,
    folder: String,
    #[serde(default)]
    file_name: String,
}

/// A database's schema saved as a snapshot (`*.dbine-schema.json`): what a
/// later "Comparar esquemas" step, or the Compare view, checks against.
async fn save_snapshot_step(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let c: SnapshotStepConfig = config(step)?;
    if c.connection_id.is_empty() {
        return Err(CommandError::BadRequest("el paso no tiene conexión".into()));
    }
    let path = out_path(&c.folder, &c.file_name, "dbine-schema.json", vars)?;
    let saved = compare_sources::save_snapshot(
        ctx.state,
        SnapshotSaveArgs {
            path: shown(&path),
            source: SnapshotSource::Live {
                connection_id: c.connection_id.clone(),
                database: c.database.clone(),
                schemas: c.schemas,
            },
        },
    )
    .await?;
    let db = if c.database.is_empty() {
        c.connection_id
    } else {
        c.database
    };
    let mut done = StepDone {
        summary: format!("Snapshot del esquema de «{db}»: {}", saved.path),
        messages: saved.warnings,
        ..Default::default()
    };
    done.outputs.insert("file".into(), saved.path);
    done.outputs
        .insert("tables".into(), saved.tables.to_string());
    done.outputs
        .insert("objects".into(), saved.objects.to_string());
    Ok(done)
}

// -- backup ------------------------------------------------------------------

#[derive(Deserialize)]
struct BackupConfig {
    #[serde(flatten)]
    target: Target,
    /// "native": the engine's own backup; "copy": DBine's copy (a script
    /// with the structure and, with `data`, the rows).
    #[serde(default = "native")]
    mode: String,
    #[serde(default)]
    options: BTreeMap<String, String>,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    file_name: String,
    #[serde(default = "yes")]
    data: bool,
}

fn native() -> String {
    "native".into()
}

fn yes() -> bool {
    true
}

async fn backup(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let mut c: BackupConfig = config(step)?;
    need_connection(&c.target)?;
    let driver = crate::commands::schema::driver_of(ctx.state, &c.target.connection_id)?;
    let spec = driver.backup();
    if c.mode == "native" {
        let Some(spec) = spec else {
            return Err(CommandError::BadRequest(
                "este motor no tiene backups propios: elegí «Copia de DBine» en el paso".into(),
            ));
        };
        // Secret options (an encryption password) come from the vault.
        if let Ok(Some(json)) =
            dbine_core::secrets::get_raw(&super::step_secret_name(&ctx.task.id, &step.id))
        {
            if let Ok(secret) = serde_json::from_str::<BTreeMap<String, String>>(&json) {
                c.options.extend(secret);
            }
        }
        let vars = super::without_db_text(vars);
        for v in c.options.values_mut() {
            *v = expand(v, &vars);
        }
        let database = (!spec.server_wide)
            .then(|| c.target.database.clone())
            .filter(|d| !d.is_empty());
        let script = driver.backup_script(&BackupAction::Backup {
            database,
            options: c.options,
        })?;
        let run_on = if spec.script_database.is_empty() {
            c.target.database.clone()
        } else {
            spec.script_database.to_string()
        };
        let key = format!("{}:{}", ctx.run_key, step.id);
        let out = crate::commands::query::run_unattended(
            ctx.state,
            &key,
            &c.target.connection_id,
            &run_on,
            &script,
            Some(false),
            10,
        )
        .await?;
        if let Some(e) = out.errors.first() {
            return Err(CommandError::Sql(error_line(e)));
        }
        let mut done = StepDone {
            summary: "Backup del motor terminado.".into(),
            ..Default::default()
        };
        done.messages = out.log.iter().map(|m| m.text.clone()).take(50).collect();
        return Ok(done);
    }
    // DBine's copy: every object of the database.
    let ext = match driver.info().language {
        dbine_driver::Language::Sql => "sql",
        dbine_driver::Language::Cql => "cql",
        dbine_driver::Language::Json => "js",
        dbine_driver::Language::Graphql => "graphql",
        _ => "txt",
    };
    let path = out_path(&c.folder, &c.file_name, ext, vars)?;
    let objects: Vec<ObjectRef> = ctx
        .state
        .meta_read(
            &c.target.connection_id,
            &c.target.database,
            crate::commands::explorer::META_LIMIT,
            |s| Box::pin(async move { s.list_objects().await }),
        )
        .await?
        .into_iter()
        .map(|o| ObjectRef {
            kind: o.kind,
            schema: o.schema,
            name: o.name,
        })
        .collect();
    if objects.is_empty() {
        return Err(CommandError::BadRequest(
            "la base no tiene objetos para copiar".into(),
        ));
    }
    let copy = crate::commands::backup::make_copy(
        ctx.state,
        ctx.app,
        crate::commands::backup::CopyArgs {
            backup_id: format!("{}-{}", ctx.run_key.replace(':', "-"), step.id),
            connection_id: c.target.connection_id.clone(),
            database: c.target.database.clone(),
            objects,
            data: c.data,
            path: shown(&path),
        },
    )
    .await?;
    let mut done = StepDone {
        summary: format!(
            "Copia de {} y {} en {}",
            plural(copy.objects, "objeto", "objetos"),
            plural(copy.rows, "fila", "filas"),
            copy.path
        ),
        ..Default::default()
    };
    done.outputs.insert("file".into(), copy.path);
    done.outputs.insert("rows".into(), copy.rows.to_string());
    Ok(done)
}

// -- document the database ---------------------------------------------------

#[derive(Deserialize)]
struct DocumentConfig {
    #[serde(flatten)]
    target: Target,
    folder: String,
    #[serde(default)]
    file_name: String,
    /// Format, schemas and parts, as the "Documentar la base" dialog has them.
    #[serde(default)]
    options: crate::dbdocs::DocOptions,
}

async fn document(ctx: &Ctx<'_>, step: &Step, vars: &Vars) -> CommandResult<StepDone> {
    let c: DocumentConfig = config(step)?;
    need_connection(&c.target)?;
    let path = out_path(&c.folder, &c.file_name, c.options.format.extension(), vars)?;
    let key = format!("{}:{}", ctx.run_key, step.id);
    let built = crate::commands::dbdocs::document(
        ctx.state,
        &key,
        &c.target.connection_id,
        &c.target.database,
        &c.options,
        &|_, _, _| {},
    )
    .await?;
    std::fs::write(&path, &built.text).map_err(|e| {
        CommandError::Internal(format!("no se pudo escribir {}: {e}", path.display()))
    })?;
    let mut done = StepDone {
        summary: format!(
            "{} y {} documentados en {}",
            plural(built.tables as u64, "tabla", "tablas"),
            plural(built.objects as u64, "objeto", "objetos"),
            shown(&path)
        ),
        messages: built.notes,
        ..Default::default()
    };
    done.outputs.insert("file".into(), shown(&path));
    done.outputs
        .insert("tables".into(), built.tables.to_string());
    Ok(done)
}

// -- run a notebook ----------------------------------------------------------

/// Where the executed notebook goes: `none`, `beside` the original or in a
/// `folder`, named `file_name` (default `{notebook}-{datetime}`).
#[derive(Deserialize, Default)]
struct NotebookSave {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    file_name: String,
}

/// The export: `none`, `html` or `markdown`; in `folder` (empty: where the
/// copy goes, else next to the notebook).
#[derive(Deserialize, Default)]
struct NotebookExport {
    #[serde(default)]
    format: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    file_name: String,
}

#[derive(Deserialize)]
struct NotebookConfig {
    #[serde(flatten)]
    run: crate::notebook::headless::Options,
    #[serde(default)]
    save: NotebookSave,
    #[serde(default)]
    export: NotebookExport,
}

/// What an export says where a chart would be: the charts are drawn by the
/// app's window, which a scheduled run doesn't have.
pub(crate) const CHART_NOTE: &str = "Los gráficos se incluyen al exportar desde la app.";

fn notebook_policy(ctx: &Ctx<'_>) -> crate::notebook::access::Policy {
    let mut dirs = crate::notebook::headless::own_dirs();
    if let Some(app) = ctx.app {
        dirs.extend(crate::commands::notebook::app_dirs(app));
    }
    crate::notebook::access::Policy::current(&dirs)
}

async fn run_notebook(
    ctx: &Ctx<'_>,
    step: &Step,
    vars: &Vars,
    notebook: Option<CommandResult<crate::notebook::Notebook>>,
) -> CommandResult<StepDone> {
    use crate::notebook::{export, headless};
    let c: NotebookConfig = config(step)?;
    let original = PathBuf::from(c.run.path.trim());
    if c.run.path.trim().is_empty() {
        return Err(CommandError::BadRequest("el paso no tiene notebook".into()));
    }
    let key = format!("{}:{}", ctx.run_key, step.id);
    // Never read again here: what runs is what the approval was checked on.
    let nb =
        notebook.ok_or_else(|| CommandError::BadRequest("el paso no tiene notebook".into()))??;
    let ran = headless::run_loaded(ctx.state, &key, &c.run, notebook_policy(ctx), nb).await?;
    let limits = headless::preview_limits(ctx.state);
    let mut vars = vars.clone();
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "notebook".into());
    vars.insert("notebook".into(), stem);
    let default_name = "{notebook}-{datetime}";
    let beside = original
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut done = StepDone::default();
    let mut parts = vec![format!(
        "{} ejecutadas",
        plural(ran.ran as u64, "celda", "celdas")
    )];

    let mut copy_folder: Option<String> = None;
    let save_folder = match c.save.mode.as_str() {
        "beside" => Some(beside.clone()),
        "folder" => Some(c.save.folder.clone()),
        _ => None,
    };
    if let Some(folder) = save_folder {
        let name = if c.save.file_name.trim().is_empty() {
            default_name
        } else {
            c.save.file_name.as_str()
        };
        let path = out_path(&folder, name, "ipynb", &vars)?;
        let same = std::fs::canonicalize(&original)
            .ok()
            .zip(std::fs::canonicalize(&path).ok())
            .is_some_and(|(a, b)| a == b)
            || path == original;
        if same {
            return Err(CommandError::BadRequest("la copia ejecutada tendría el mismo nombre que el notebook: cambiá el nombre del archivo (el original no se sobrescribe)".into()));
        }
        let text = crate::notebook::serialize(&ran.notebook, limits);
        crate::commands::projects::atomic_write(&path, text.as_bytes())?;
        parts.push(format!("guardado en {}", shown(&path)));
        done.outputs.insert("notebook".into(), shown(&path));
        done.outputs.insert("file".into(), shown(&path));
        copy_folder = path.parent().map(|p| p.to_string_lossy().into_owned());
    }
    let format = c.export.format.as_str();
    if format == "html" || format == "markdown" {
        let folder = if !c.export.folder.trim().is_empty() {
            c.export.folder.clone()
        } else {
            copy_folder.unwrap_or(beside)
        };
        let name = if c.export.file_name.trim().is_empty() {
            default_name
        } else {
            c.export.file_name.as_str()
        };
        let ext = if format == "html" { "html" } else { "md" };
        let path = out_path(&folder, name, ext, &vars)?;
        let images = export::CellImages::new();
        let text = if format == "html" {
            export::html_with_note(&ran.notebook, limits, &images, Some(CHART_NOTE))
        } else {
            export::markdown_with_note(&ran.notebook, limits, &images, "", Some(CHART_NOTE)).0
        };
        crate::commands::projects::atomic_write(&path, text.as_bytes())?;
        parts.push(format!("exportado a {}", shown(&path)));
        done.outputs.insert(ext.into(), shown(&path));
        done.outputs.insert("file".into(), shown(&path));
    }
    done.outputs.insert("cells".into(), ran.ran.to_string());
    if let Some((cell, why)) = ran.failure {
        let mut msg = format!("la celda «{cell}» falló: {why}");
        if done.outputs.contains_key("file") {
            msg.push_str(&format!(" ({})", parts[1..].join("; ")));
        }
        return Err(CommandError::Sql(msg));
    }
    done.summary = format!(
        "Notebook {}: {}.",
        original
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        parts.join("; ")
    );
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_step_reads_old_and_new_sources() {
        let old: SourceSide =
            serde_json::from_value(serde_json::json!({"connection_id": "a", "database": "main"}))
                .unwrap();
        assert!(
            matches!(old.spec(&Vars::new()), SideSpec::Live { connection_id, .. } if connection_id == "a")
        );
        let git: SourceSide = serde_json::from_value(serde_json::json!(
            {"type": "git", "project_id": "p", "rev": "v1", "path": "x.dbine-schema.json"}
        ))
        .unwrap();
        assert!(matches!(git.spec(&Vars::new()), SideSpec::Git { rev, .. } if rev == "v1"));
        let mut v = Vars::new();
        v.insert("date".into(), "2026-12-04".into());
        let s: SourceSide = serde_json::from_value(serde_json::json!(
            {"type": "snapshot", "path": "/s/{date}.dbine-schema.json"}
        ))
        .unwrap();
        assert!(
            matches!(s.spec(&v), SideSpec::Snapshot { path } if path == "/s/2026-12-04.dbine-schema.json")
        );
        assert!(
            serde_json::from_value::<SourceSide>(serde_json::json!({"type": "ftp", "path": "x"}))
                .is_err(),
            "an unknown kind of side isn't read as a live one"
        );
        // Database text in the variables doesn't choose the file.
        let mut v = Vars::new();
        v.insert("results".into(), "/etc/passwd".into());
        v.insert("steps.1.answer".into(), "/tmp/x".into());
        for path in ["{results}", "/s/{steps.1.answer}.dbine-schema.json"] {
            let s: SourceSide =
                serde_json::from_value(serde_json::json!({"type": "folder", "path": path}))
                    .unwrap();
            assert!(
                matches!(s.spec(&v), SideSpec::Folder { path: p } if p == path),
                "{path}"
            );
        }
    }

    #[test]
    fn output_paths() {
        let dir = std::env::temp_dir().join(format!("dbine-task-paths-{}", std::process::id()));
        let mut v = Vars::new();
        v.insert("task".into(), "ventas/día".into());
        v.insert("date".into(), "2026-10-08".into());
        let p = out_path(&dir.to_string_lossy(), "{task}_{date}", "csv", &v).unwrap();
        assert_eq!(
            p.file_name().unwrap().to_string_lossy(),
            "ventas_día_2026-10-08.csv"
        );
        let p = out_path(&dir.to_string_lossy(), "reporte.CSV", "csv", &v).unwrap();
        assert_eq!(p.file_name().unwrap().to_string_lossy(), "reporte.CSV");
        assert!(out_path("", "x", "csv", &v).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
