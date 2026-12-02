//! Server jobs ([`dbine_driver::Session::jobs`]): the work Pinecone runs on
//! its own, of three kinds, each with its id:
//!
//! - a serverless index's **backup schedule** (API 2026-04,
//!   `GET /indexes/<index>/backup-schedules`), `schedule:<index>/<id>`: a
//!   daily, weekly or monthly backup kept for so many days. Its runs are the
//!   backups it made (`GET /backup-schedules/<id>/history`); it is enabled
//!   and disabled with `PATCH /backup-schedules/<id>`. It can't be run on
//!   demand: a backup now is made from the Backups tab.
//! - an index's **bulk import** (`GET /indexes/<index>/bulk/imports`, on
//!   the index's host), `import:<index>/<id>`: one run, from object
//!   storage, that can be canceled while it's pending or in progress.
//! - a **restore job** (`GET /restore-jobs`), `restore:<id>`: the making
//!   of a new index from a backup, which Pinecone runs to the end.

use crate::backup::{next_token, page_path, plain};
use crate::index::{seg, Deployment, IndexInfo};
use crate::PineconeSession;
use dbine_driver::jobs::MAX_JOB_RUNS;
use dbine_driver::{
    kinds, Confidence, DependencyReport, DependencyTarget, Dependent, Error, JobDependent,
    JobDetail, JobList, JobOutcome, JobRun, JobStep, PropertyInfo, Relation, Result, ServerJob,
};
use dbine_driver_elasticsearch::json::{Obj, J};

pub const SCHEDULE_KIND: &str = "Backup programado";
pub const IMPORT_KIND: &str = "Importación";
pub const RESTORE_KIND: &str = "Restauración";
pub const CONVERSION_KIND: &str = "Conversión a documentos";

const SCHEDULE: &str = "schedule:";
const IMPORT: &str = "import:";
const RESTORE: &str = "restore:";
const CONVERSION: &str = "conversion:";

/// Indexes whose jobs are read, at most.
pub const MAX_INDEXES: usize = 100;
/// Most entries one page of Pinecone's lists holds.
const PAGE: u32 = 100;

pub const RUN_SCHEDULE: &str = "Pinecone hace cada backup de un programa a su hora: no se corre a pedido. Un backup en el momento se hace desde la pestaña Backups.";
pub const STOP_SCHEDULE: &str = "Un backup programado no se detiene: Pinecone lo hace a su hora y termina solo. Deshabilitar el programa evita los siguientes.";
pub const RUN_IMPORT: &str = "Pinecone corre cada importación una sola vez: para volver a importar, se empieza una nueva con POST /indexes/<índice>/bulk/imports.";
pub const ENABLE_IMPORT: &str = "Una importación no tiene programa: no se habilita ni se deshabilita; mientras está pendiente o en curso, se cancela.";
pub const RUN_RESTORE: &str = "Pinecone corre cada restauración una sola vez: para restaurar de nuevo, se crea otro índice desde el backup en la pestaña Backups.";
pub const STOP_RESTORE: &str = "Pinecone no detiene una restauración en curso: termina sola, y después se puede borrar el índice que crea.";
pub const ENABLE_RESTORE: &str =
    "Una restauración no tiene programa: no se habilita ni se deshabilita.";
pub const RUN_CONVERSION: &str = "Pinecone corre cada conversión una sola vez: para convertir de nuevo, se pide otra con POST /indexes/<índice>/convert y un índice nuevo.";
pub const ENABLE_CONVERSION: &str = "Una conversión no tiene programa: no se habilita ni se deshabilita; mientras está pendiente o en curso, se cancela.";

/// What a job's id names.
#[derive(Debug, PartialEq, Eq)]
pub enum JobId<'a> {
    Schedule { index: &'a str, id: &'a str },
    Import { index: &'a str, id: &'a str },
    Restore(&'a str),
    Conversion(&'a str),
}

pub fn schedule_id(index: &str, id: &str) -> String {
    format!("{SCHEDULE}{index}/{id}")
}

pub fn import_id(index: &str, id: &str) -> String {
    format!("{IMPORT}{index}/{id}")
}

pub fn restore_id(id: &str) -> String {
    format!("{RESTORE}{id}")
}

pub fn conversion_id(id: &str) -> String {
    format!("{CONVERSION}{id}")
}

fn pair(rest: &str) -> Option<(&str, &str)> {
    let (i, j) = rest.split_once('/')?;
    (plain(i) && plain(j)).then_some((i, j))
}

pub fn parse_id(id: &str) -> Result<JobId<'_>> {
    let bad = || {
        Error::Query(format!(
            "«{id}» no es un job de Pinecone: schedule:<índice>/<id>, import:<índice>/<id> o restore:<id>."
        ))
    };
    if let Some(rest) = id.strip_prefix(SCHEDULE) {
        let (index, id) = pair(rest).ok_or_else(bad)?;
        return Ok(JobId::Schedule { index, id });
    }
    if let Some(rest) = id.strip_prefix(IMPORT) {
        let (index, id) = pair(rest).ok_or_else(bad)?;
        return Ok(JobId::Import { index, id });
    }
    if let Some(c) = id.strip_prefix(CONVERSION) {
        return if plain(c) {
            Ok(JobId::Conversion(c))
        } else {
            Err(bad())
        };
    }
    match id.strip_prefix(RESTORE) {
        Some(r) if plain(r) => Ok(JobId::Restore(r)),
        _ => Err(bad()),
    }
}

/// A time Pinecone reports (RFC 3339, or `2026-04-03 06:00:00 +0000` in
/// the schedules), as a UTC instant.
fn instant(v: Option<&J>) -> Option<chrono::DateTime<chrono::Utc>> {
    let t = v?.as_str()?.trim();
    chrono::DateTime::parse_from_rfc3339(t)
        .or_else(|_| chrono::DateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S %z"))
        .ok()
        .map(|d| d.with_timezone(&chrono::Utc))
}

/// A time Pinecone reports, in RFC 3339 UTC (as it came when it isn't one
/// DBine reads).
pub fn time(v: Option<&J>) -> Option<String> {
    match instant(v) {
        Some(d) => Some(d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        None => v
            .and_then(J::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string),
    }
}

/// Unix milliseconds of a reported time.
pub fn millis(v: Option<&J>) -> Option<i64> {
    instant(v).map(|d| d.timestamp_millis())
}

fn duration(from: Option<&J>, to: Option<&J>) -> Option<u64> {
    let (a, b) = (millis(from)?, millis(to)?);
    (b >= a).then(|| (b - a) as u64)
}

/// A status as Pinecone writes it (`Ready`, `InProgress`, `Completed`…).
pub fn outcome(status: &str) -> JobOutcome {
    match status
        .to_ascii_lowercase()
        .replace(['_', ' ', '-'], "")
        .as_str()
    {
        "ready" | "completed" | "succeeded" | "success" => JobOutcome::Succeeded,
        "failed" | "error" | "initializationfailed" => JobOutcome::Failed,
        "cancelled" | "canceled" => JobOutcome::Canceled,
        "pending" | "inprogress" | "running" | "initializing" | "creating" => JobOutcome::Running,
        _ => JobOutcome::Unknown,
    }
}

fn text(j: &J, key: &str) -> Option<String> {
    j.get(key)
        .filter(|v| !matches!(v, J::Null))
        .map(J::text)
        .filter(|t| !t.is_empty())
}

fn status(j: &J) -> String {
    text(j, "status").unwrap_or_default()
}

fn prop(label: &str, value: Option<String>) -> Option<PropertyInfo> {
    value.map(|value| PropertyInfo {
        group: String::new(),
        label: label.into(),
        value,
    })
}

fn request(line: String, body: Obj) -> String {
    format!("{line}\n{}\n", J::Obj(body).pretty())
}

/// The `data` of every page.
fn items(pages: &[J]) -> Vec<J> {
    pages
        .iter()
        .flat_map(|p| {
            p.get("data")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .to_vec()
        })
        .collect()
}

/// The backups a schedule made (its history without the one planned
/// next), newest first.
pub fn made(history: &J) -> Vec<&J> {
    let mut out: Vec<&J> = history
        .get("data")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|b| status(b) != "Scheduled")
        .collect();
    out.sort_by_key(|b| std::cmp::Reverse(millis(b.get("created_at"))));
    out
}

/// A schedule of `index` (`GET /indexes/<index>/backup-schedules`); `last`,
/// the last backup it made.
pub fn schedule_job(index: &str, s: &J, last: Option<&J>, read_only: bool) -> ServerJob {
    let sid = text(s, "schedule_id").unwrap_or_default();
    let enabled = s.get("enabled").and_then(J::as_bool).unwrap_or(false);
    ServerJob {
        id: schedule_id(index, &sid),
        name: text(s, "name").unwrap_or_else(|| sid.clone()),
        kind: SCHEDULE_KIND.into(),
        group: Some(index.into()),
        description: Some(match text(s, "retention_expire_after_days") {
            Some(d) => format!("Backup del índice «{index}»; cada uno se guarda {d} días."),
            None => format!("Backup del índice «{index}»."),
        }),
        owner: None,
        enabled,
        schedule: text(s, "frequency"),
        running: last.is_some_and(|l| outcome(&status(l)) == JobOutcome::Running),
        last_outcome: last.map(|l| outcome(&status(l))),
        last_started: last.and_then(|l| time(l.get("created_at"))),
        last_duration_ms: None,
        next_run: if enabled {
            time(s.get("next_scheduled_run"))
        } else {
            None
        },
        can_run: false,
        can_stop: false,
        can_enable: !read_only,
        has_history: true,
        has_script: true,
        system: false,
    }
}

/// A backup a schedule made, as a run.
pub fn schedule_run(b: &J) -> JobRun {
    let name = text(b, "name").unwrap_or_default();
    JobRun {
        id: text(b, "backup_id"),
        started: time(b.get("created_at")),
        duration_ms: None,
        outcome: outcome(&status(b)),
        trigger: Some("programada".into()),
        message: Some(match text(b, "record_count") {
            Some(n) => format!("{name}: {n} registros"),
            None => name,
        }),
        steps: Vec::new(),
    }
}

pub fn schedule_detail(index: &str, s: &J, last: Option<&J>, read_only: bool) -> JobDetail {
    let job = schedule_job(index, s, last, read_only);
    let properties = [
        prop("Frecuencia", text(s, "frequency")),
        prop(
            "Retención",
            text(s, "retention_expire_after_days").map(|d| format!("{d} días")),
        ),
        prop("Tipo", text(s, "schedule_type")),
        prop("ID del programa", text(s, "schedule_id")),
        prop("ID del índice", text(s, "index_id")),
        prop("ID del proyecto", text(s, "project_id")),
        prop("Creado", time(s.get("created_at"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    JobDetail {
        steps: vec![JobStep {
            name: "Backup".into(),
            kind: Some("backup".into()),
            target: Some(index.into()),
            command: Some(format!("POST /indexes/{}/backups", seg(index))),
        }],
        schedules: Vec::new(),
        properties,
        notes: vec![RUN_SCHEDULE.into()],
        job,
    }
}

pub fn schedule_script(index: &str, s: &J) -> String {
    let mut body: Obj = vec![("name".into(), J::Str(text(s, "name").unwrap_or_default()))];
    body.push((
        "schedule".into(),
        J::Obj(vec![
            (
                "type".into(),
                J::Str(text(s, "schedule_type").unwrap_or_else(|| "time-based".into())),
            ),
            (
                "frequency".into(),
                J::Str(text(s, "frequency").unwrap_or_else(|| "daily".into())),
            ),
        ]),
    ));
    if let Some(d) = s
        .get("retention_expire_after_days")
        .filter(|d| d.as_u64().is_some())
    {
        body.push((
            "retention".into(),
            J::Obj(vec![("expire_after_days".into(), d.clone())]),
        ));
    }
    request(
        format!("POST /indexes/{}/backup-schedules", seg(index)),
        body,
    )
}

/// An import of `index` (`GET /bulk/imports` on its host).
pub fn import_job(index: &str, i: &J, read_only: bool) -> ServerJob {
    let id = text(i, "id").unwrap_or_default();
    let outcome = outcome(&status(i));
    let running = outcome == JobOutcome::Running;
    ServerJob {
        id: import_id(index, &id),
        name: format!("Importación {id}"),
        kind: IMPORT_KIND.into(),
        group: Some(index.into()),
        description: text(i, "uri"),
        owner: None,
        enabled: true,
        schedule: None,
        running,
        last_outcome: Some(outcome),
        last_started: time(i.get("createdAt")),
        last_duration_ms: duration(i.get("createdAt"), i.get("finishedAt")),
        next_run: None,
        can_run: false,
        can_stop: running && !read_only,
        can_enable: false,
        has_history: true,
        has_script: true,
        system: false,
    }
}

pub fn import_run(i: &J) -> JobRun {
    JobRun {
        id: text(i, "id"),
        started: time(i.get("createdAt")),
        duration_ms: duration(i.get("createdAt"), i.get("finishedAt")),
        outcome: outcome(&status(i)),
        trigger: Some("manual".into()),
        message: text(i, "error")
            .or_else(|| text(i, "recordsImported").map(|n| format!("{n} registros importados"))),
        steps: Vec::new(),
    }
}

pub fn import_detail(index: &str, i: &J, read_only: bool) -> JobDetail {
    let properties = [
        prop("URI", text(i, "uri")),
        prop("Estado", text(i, "status")),
        prop(
            "Avance",
            text(i, "percentComplete").map(|p| format!("{p} %")),
        ),
        prop("Registros importados", text(i, "recordsImported")),
        prop("Error", text(i, "error")),
        prop("Creada", time(i.get("createdAt"))),
        prop("Terminada", time(i.get("finishedAt"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    JobDetail {
        job: import_job(index, i, read_only),
        steps: vec![JobStep {
            name: "Importación".into(),
            kind: Some("bulk import".into()),
            target: Some(index.into()),
            command: text(i, "uri"),
        }],
        schedules: Vec::new(),
        properties,
        notes: vec![
            "Pinecone corre cada importación una sola vez: no se programa ni se vuelve a correr. Mientras está pendiente o en curso, se puede cancelar."
                .into(),
        ],
    }
}

pub fn import_script(index: &str, i: &J) -> String {
    request(
        format!("POST /indexes/{}/bulk/imports", seg(index)),
        vec![("uri".into(), J::Str(text(i, "uri").unwrap_or_default()))],
    )
}

/// A restore job (`GET /restore-jobs`).
pub fn restore_job(r: &J) -> ServerJob {
    let id = text(r, "restore_job_id").unwrap_or_default();
    let target = text(r, "target_index_name").unwrap_or_default();
    let outcome = outcome(&status(r));
    ServerJob {
        id: restore_id(&id),
        name: format!("Restauración de {target}"),
        kind: RESTORE_KIND.into(),
        group: Some(target),
        description: text(r, "backup_id").map(|b| format!("Desde el backup {b}.")),
        owner: None,
        enabled: true,
        schedule: None,
        running: outcome == JobOutcome::Running,
        last_outcome: Some(outcome),
        last_started: time(r.get("created_at")),
        last_duration_ms: duration(r.get("created_at"), r.get("completed_at")),
        next_run: None,
        can_run: false,
        can_stop: false,
        can_enable: false,
        has_history: true,
        has_script: true,
        system: false,
    }
}

pub fn restore_run(r: &J) -> JobRun {
    JobRun {
        id: text(r, "restore_job_id"),
        started: time(r.get("created_at")),
        duration_ms: duration(r.get("created_at"), r.get("completed_at")),
        outcome: outcome(&status(r)),
        trigger: Some("manual".into()),
        message: text(r, "percent_complete").map(|p| format!("{p} %")),
        steps: Vec::new(),
    }
}

pub fn restore_detail(r: &J) -> JobDetail {
    let properties = [
        prop("Backup", text(r, "backup_id")),
        prop("Índice nuevo", text(r, "target_index_name")),
        prop("ID del índice", text(r, "target_index_id")),
        prop("Estado", text(r, "status")),
        prop(
            "Avance",
            text(r, "percent_complete").map(|p| format!("{p} %")),
        ),
        prop("Creada", time(r.get("created_at"))),
        prop("Terminada", time(r.get("completed_at"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    JobDetail {
        job: restore_job(r),
        steps: vec![JobStep {
            name: "Restauración".into(),
            kind: Some("restore".into()),
            target: text(r, "target_index_name"),
            command: text(r, "backup_id")
                .map(|b| format!("POST /backups/{}/create-index", seg(&b))),
        }],
        schedules: Vec::new(),
        properties,
        notes: vec![STOP_RESTORE.into()],
    }
}

pub fn restore_script(r: &J) -> String {
    request(
        format!(
            "POST /backups/{}/create-index",
            seg(&text(r, "backup_id").unwrap_or_default())
        ),
        vec![(
            "name".into(),
            J::Str(text(r, "target_index_name").unwrap_or_default()),
        )],
    )
}

/// A conversion job (API 2026-07, `GET /conversion-jobs`): a vector index
/// made into a new document index.
pub fn conversion_job(c: &J, read_only: bool) -> ServerJob {
    let id = text(c, "conversion_job_id").unwrap_or_default();
    let target = text(c, "target_index_name").unwrap_or_default();
    let outcome = outcome(&status(c));
    let running = outcome == JobOutcome::Running;
    ServerJob {
        id: conversion_id(&id),
        name: format!(
            "Conversión de {} en {target}",
            text(c, "source_index_name").unwrap_or_default()
        ),
        kind: CONVERSION_KIND.into(),
        group: Some(target),
        description: text(c, "source_index_name")
            .map(|s| format!("El índice de vectores «{s}» pasa a uno de documentos.")),
        owner: None,
        enabled: true,
        schedule: None,
        running,
        last_outcome: Some(outcome),
        last_started: time(c.get("created_at")),
        last_duration_ms: duration(c.get("created_at"), c.get("completed_at")),
        next_run: None,
        can_run: false,
        can_stop: running && !read_only,
        can_enable: false,
        has_history: true,
        has_script: true,
        system: false,
    }
}

pub fn conversion_run(c: &J) -> JobRun {
    JobRun {
        id: text(c, "conversion_job_id"),
        started: time(c.get("created_at")),
        duration_ms: duration(c.get("created_at"), c.get("completed_at")),
        outcome: outcome(&status(c)),
        trigger: Some("manual".into()),
        message: text(c, "error")
            .or_else(|| text(c, "records_converted").map(|n| format!("{n} registros convertidos"))),
        steps: Vec::new(),
    }
}

pub fn conversion_detail(c: &J, read_only: bool) -> JobDetail {
    let properties = [
        prop("Índice de origen", text(c, "source_index_name")),
        prop("Índice nuevo", text(c, "target_index_name")),
        prop("Estado", text(c, "status")),
        prop(
            "Avance",
            text(c, "percent_complete").map(|p| format!("{p} %")),
        ),
        prop("Registros convertidos", text(c, "records_converted")),
        prop("Registros omitidos", text(c, "records_skipped")),
        prop(
            "Si un registro no entra",
            c.at(&["error_mode", "on_error"]).map(J::text),
        ),
        prop("Error", text(c, "error")),
        prop("Creada", time(c.get("created_at"))),
        prop("Terminada", time(c.get("completed_at"))),
    ]
    .into_iter()
    .flatten()
    .collect();
    JobDetail {
        job: conversion_job(c, read_only),
        steps: vec![JobStep {
            name: "Conversión".into(),
            kind: Some("convert".into()),
            target: text(c, "target_index_name"),
            command: text(c, "source_index_name")
                .map(|s| format!("POST /indexes/{}/convert", seg(&s))),
        }],
        schedules: Vec::new(),
        properties,
        notes: vec![
            "Pinecone convierte una sola vez: el índice de origen no cambia, y el nuevo tiene sus registros de cuando empezó el job. Mientras está pendiente o en curso, se puede cancelar; el índice nuevo queda entonces sin datos usables."
                .into(),
        ],
    }
}

/// The request that converts `source` into `target`'s schema (a document
/// index's description), with the job's error mode.
pub fn conversion_script(source: &str, target: &crate::index::IndexInfo, job: &J) -> String {
    let fields: Obj = target
        .fields()
        .into_iter()
        .filter_map(|(k, v)| crate::documents::create_field(v).map(|f| (k.to_string(), f)))
        .collect();
    let mut body: Obj = vec![
        ("name".into(), J::Str(target.name.clone())),
        (
            "schema".into(),
            J::Obj(vec![("fields".into(), J::Obj(fields))]),
        ),
    ];
    if let Some(e) = job.get("error_mode").filter(|e| e.as_obj().is_some()) {
        body.push(("error_mode".into(), e.clone()));
    }
    request(format!("POST /indexes/{}/convert", seg(source)), body)
}

/// The request that converts a vector index into a new document index,
/// `<name>-docs`: its dense vector as the field `values`, its sparse one as
/// `sparse_values` (Pinecone fills each from the records), the metadata as
/// it is. Pinecone converts serverless and BYOC indexes, not pod ones.
pub fn convert_request(info: &IndexInfo) -> Result<String> {
    if info.document {
        return Err(Error::Query(format!(
            "«{}» ya es un índice de documentos.",
            info.name
        )));
    }
    if !backupable(info) {
        return Err(Error::Unsupported(format!(
            "Pinecone convierte índices serverless y BYOC, no de pods: «{}» se pasa haciendo una colección y cargándola en un índice nuevo.",
            info.name
        )));
    }
    let mut fields: Obj = Vec::new();
    if info.vector_type == crate::index::VectorType::Dense {
        let mut f: Obj = vec![("type".into(), J::Str("dense_vector".into()))];
        if let Some(d) = info.dimension {
            f.push(("dimension".into(), J::Num(d.into())));
        }
        f.push((
            "metric".into(),
            J::Str(if info.metric.is_empty() {
                "cosine".into()
            } else {
                info.metric.clone()
            }),
        ));
        fields.push((crate::index::VALUES.into(), J::Obj(f)));
    }
    if info.has_sparse() {
        fields.push((
            crate::index::SPARSE.into(),
            J::Obj(vec![("type".into(), J::Str("sparse_vector".into()))]),
        ));
    }
    let mut name: String = format!("{}-docs", info.name);
    name.truncate(45);
    let name = name.trim_end_matches('-').to_string();
    Ok(request(
        format!("POST /indexes/{}/convert", seg(&info.name)),
        vec![
            ("name".into(), J::Str(name)),
            (
                "schema".into(),
                J::Obj(vec![("fields".into(), J::Obj(fields))]),
            ),
            (
                "error_mode".into(),
                J::Obj(vec![("on_error".into(), J::Str("abort".into()))]),
            ),
        ],
    )
    .trim_end()
    .to_string())
}

/// Pinecone backs up (and imports into) serverless and BYOC indexes, not
/// pod ones.
pub fn backupable(i: &IndexInfo) -> bool {
    i.deployment != Deployment::Pod
}

fn index_dependent(index: &str, detail: &str) -> Dependent {
    Dependent {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: index.into(),
        parent: None,
        relation: Relation::Code,
        confidence: Confidence::Confirmed,
        detail: Some(detail.into()),
        mentions: Vec::new(),
    }
}

impl PineconeSession {
    fn writable(&self, refusal: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(refusal.into()));
        }
        Ok(())
    }

    pub(crate) async fn schedules_of(&self, index: &str) -> Result<Vec<J>> {
        let pages = self
            .control_pages(&format!("/indexes/{}/backup-schedules", seg(index)))
            .await?;
        Ok(items(&pages))
    }

    async fn schedule_history(&self, sid: &str, limit: u32) -> Result<J> {
        self.control_call(
            "GET",
            &format!("/backup-schedules/{}/history?limit={limit}", seg(sid)),
            None,
        )
        .await
    }

    async fn last_backup(&self, sid: &str) -> Option<J> {
        let h = self.schedule_history(sid, 5).await.ok()?;
        made(&h).first().map(|b| (*b).clone())
    }

    /// Every import of an index (`GET /bulk/imports` on its host, paged).
    pub(crate) async fn imports_of(&self, info: &IndexInfo) -> Result<Vec<J>> {
        let mut pages = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..crate::backup::MAX_PAGES {
            let answer = self
                .data_call(
                    info,
                    "GET",
                    &page_path("/bulk/imports", token.as_deref()),
                    None,
                )
                .await?;
            token = next_token(&answer);
            pages.push(answer);
            if token.is_none() {
                break;
            }
        }
        Ok(items(&pages))
    }

    pub(crate) async fn restore_jobs(&self) -> Result<Vec<J>> {
        Ok(items(&self.control_pages("/restore-jobs").await?))
    }

    /// The conversion jobs (API 2026-07); none where the connection doesn't
    /// speak it (Pinecone Local).
    pub(crate) async fn conversions(&self) -> Result<Vec<J>> {
        if !self.speaks_documents() {
            return Ok(Vec::new());
        }
        Ok(items(
            &self
                .control_pages_as("/conversion-jobs", Some(crate::route::DOCUMENTS_VERSION))
                .await?,
        ))
    }

    async fn conversion(&self, id: &str) -> Result<J> {
        let url = format!("{}/conversion-jobs/{}", self.control, seg(id));
        self.send_as("GET", &url, None, Some(crate::route::DOCUMENTS_VERSION))
            .await
    }

    pub(crate) async fn cancel_conversion(&self, id: &str) -> Result<()> {
        self.writable("Conexión de solo lectura: no se puede cancelar la conversión.")?;
        let url = format!("{}/conversion-jobs/{}/cancel", self.control, seg(id));
        self.send_as("POST", &url, None, Some(crate::route::DOCUMENTS_VERSION))
            .await?;
        Ok(())
    }

    pub(crate) async fn job_list(&self) -> Result<JobList> {
        let indexes = self.list_indexes().await?;
        let mut out = JobList::default();
        let mut backed: Vec<&std::sync::Arc<IndexInfo>> =
            indexes.iter().filter(|i| backupable(i)).collect();
        backed.sort_by_key(|i| i.name.to_lowercase());
        if backed.len() > MAX_INDEXES {
            out.notes.push(format!(
                "Se listan los jobs de {MAX_INDEXES} de los {} índices.",
                backed.len()
            ));
            backed.truncate(MAX_INDEXES);
        }
        let (mut read, mut failed) = (false, None);
        for i in &backed {
            match self.schedules_of(&i.name).await {
                Ok(list) => {
                    read = true;
                    for s in &list {
                        let last = match text(s, "schedule_id") {
                            Some(sid) => self.last_backup(&sid).await,
                            None => None,
                        };
                        out.jobs
                            .push(schedule_job(&i.name, s, last.as_ref(), self.read_only));
                    }
                }
                Err(e) => failed = Some(e),
            }
        }
        if let (false, Some(e)) = (read, failed) {
            out.notes
                .push(format!("No se pudieron leer los backups programados: {e}"));
        }
        let (mut read, mut failed) = (false, None);
        for i in backed.iter().filter(|i| i.ready) {
            match self.imports_of(i).await {
                Ok(list) => {
                    read = true;
                    out.jobs.extend(
                        list.iter()
                            .map(|imp| import_job(&i.name, imp, self.read_only)),
                    );
                }
                Err(e) => failed = Some(e),
            }
        }
        if let (false, Some(e)) = (read, failed) {
            out.notes
                .push(format!("No se pudieron leer las importaciones: {e}"));
        }
        match self.restore_jobs().await {
            Ok(list) => out.jobs.extend(list.iter().map(restore_job)),
            Err(e) => out
                .notes
                .push(format!("No se pudieron leer las restauraciones: {e}")),
        }
        match self.conversions().await {
            Ok(list) => out
                .jobs
                .extend(list.iter().map(|c| conversion_job(c, self.read_only))),
            Err(e) => out.notes.push(format!(
                "No se pudieron leer las conversiones a documentos: {e}"
            )),
        }
        Ok(out)
    }

    async fn schedule(&self, sid: &str) -> Result<J> {
        self.control_call("GET", &format!("/backup-schedules/{}", seg(sid)), None)
            .await
    }

    async fn import(&self, index: &str, id: &str) -> Result<J> {
        let info = self.index(index, true).await?;
        self.data_call(&info, "GET", &format!("/bulk/imports/{}", seg(id)), None)
            .await
    }

    async fn restore(&self, id: &str) -> Result<J> {
        self.control_call("GET", &format!("/restore-jobs/{}", seg(id)), None)
            .await
    }

    pub(crate) async fn job_detail_of(&self, id: &str) -> Result<JobDetail> {
        match parse_id(id)? {
            JobId::Schedule { index, id } => {
                let s = self.schedule(id).await?;
                let last = self.last_backup(id).await;
                Ok(schedule_detail(index, &s, last.as_ref(), self.read_only))
            }
            JobId::Import { index, id } => Ok(import_detail(
                index,
                &self.import(index, id).await?,
                self.read_only,
            )),
            JobId::Restore(id) => Ok(restore_detail(&self.restore(id).await?)),
            JobId::Conversion(id) => Ok(conversion_detail(
                &self.conversion(id).await?,
                self.read_only,
            )),
        }
    }

    pub(crate) async fn job_runs_of(&self, id: &str, limit: u32) -> Result<Vec<JobRun>> {
        let limit = limit.clamp(1, MAX_JOB_RUNS);
        match parse_id(id)? {
            JobId::Schedule { id, .. } => {
                let h = self.schedule_history(id, limit.min(PAGE)).await?;
                Ok(made(&h)
                    .into_iter()
                    .take(limit as usize)
                    .map(schedule_run)
                    .collect())
            }
            JobId::Import { index, id } => Ok(vec![import_run(&self.import(index, id).await?)]),
            JobId::Restore(id) => Ok(vec![restore_run(&self.restore(id).await?)]),
            JobId::Conversion(id) => Ok(vec![conversion_run(&self.conversion(id).await?)]),
        }
    }

    pub(crate) async fn job_enable(&self, id: &str, on: bool) -> Result<()> {
        match parse_id(id)? {
            JobId::Schedule { id, .. } => {
                self.writable(if on {
                    "Conexión de solo lectura: no se puede habilitar el backup programado."
                } else {
                    "Conexión de solo lectura: no se puede deshabilitar el backup programado."
                })?;
                let body = J::Obj(vec![("enabled".into(), J::Bool(on))]).compact();
                self.control_call(
                    "PATCH",
                    &format!("/backup-schedules/{}", seg(id)),
                    Some(&body),
                )
                .await?;
                Ok(())
            }
            JobId::Import { .. } => Err(Error::Unsupported(ENABLE_IMPORT.into())),
            JobId::Restore(_) => Err(Error::Unsupported(ENABLE_RESTORE.into())),
            JobId::Conversion(_) => Err(Error::Unsupported(ENABLE_CONVERSION.into())),
        }
    }

    pub(crate) async fn job_stop(&self, id: &str) -> Result<()> {
        match parse_id(id)? {
            JobId::Import { index, id } => {
                self.writable("Conexión de solo lectura: no se puede cancelar la importación.")?;
                let info = self.index(index, true).await?;
                self.data_call(&info, "DELETE", &format!("/bulk/imports/{}", seg(id)), None)
                    .await?;
                Ok(())
            }
            JobId::Schedule { .. } => Err(Error::Unsupported(STOP_SCHEDULE.into())),
            JobId::Restore(_) => Err(Error::Unsupported(STOP_RESTORE.into())),
            JobId::Conversion(id) => self.cancel_conversion(id).await,
        }
    }

    pub(crate) async fn job_run(&self, id: &str) -> Result<()> {
        Err(Error::Unsupported(
            match parse_id(id)? {
                JobId::Schedule { .. } => RUN_SCHEDULE,
                JobId::Import { .. } => RUN_IMPORT,
                JobId::Restore(_) => RUN_RESTORE,
                JobId::Conversion(_) => RUN_CONVERSION,
            }
            .into(),
        ))
    }

    pub(crate) async fn job_script_of(&self, id: &str) -> Result<String> {
        match parse_id(id)? {
            JobId::Schedule { index, id } => Ok(schedule_script(index, &self.schedule(id).await?)),
            JobId::Import { index, id } => Ok(import_script(index, &self.import(index, id).await?)),
            JobId::Restore(id) => Ok(restore_script(&self.restore(id).await?)),
            JobId::Conversion(id) => {
                let c = self.conversion(id).await?;
                let source = text(&c, "source_index_name").unwrap_or_default();
                let target = self
                    .index(&text(&c, "target_index_name").unwrap_or_default(), false)
                    .await?;
                Ok(conversion_script(&source, &target, &c))
            }
        }
    }

    /// The jobs that work on an index: its schedules and its imports.
    pub(crate) async fn job_dependents_of(
        &self,
        target: &DependencyTarget,
    ) -> Result<DependencyReport> {
        let mut r = DependencyReport::default();
        let o = &target.object;
        if o.kind != kinds::COLLECTION || target.column.is_some() {
            return Ok(r);
        }
        let info = self.index(&o.name, false).await?;
        if !backupable(&info) {
            return Ok(r);
        }
        let dependent = |id: String, name: String, kind: &str, step: &str| JobDependent {
            id,
            name,
            kind: kind.into(),
            group: Some(o.name.clone()),
            steps: vec![step.into()],
            confidence: Confidence::Confirmed,
            mentions: Vec::new(),
        };
        match self.schedules_of(&o.name).await {
            Ok(list) => r.jobs.extend(list.iter().map(|s| {
                let job = schedule_job(&o.name, s, None, true);
                dependent(job.id, job.name, SCHEDULE_KIND, "Backup")
            })),
            Err(e) => r
                .job_notes
                .push(format!("No se pudieron leer los backups programados: {e}")),
        }
        if info.ready {
            match self.imports_of(&info).await {
                Ok(list) => r.jobs.extend(list.iter().map(|i| {
                    let job = import_job(&o.name, i, true);
                    dependent(job.id, job.name, IMPORT_KIND, "Importación")
                })),
                Err(e) => r
                    .job_notes
                    .push(format!("No se pudieron leer las importaciones: {e}")),
            }
        }
        Ok(r)
    }

    /// What a job works on: its index.
    pub(crate) async fn job_references_of(&self, id: &str) -> Result<DependencyReport> {
        let item = match parse_id(id)? {
            JobId::Schedule { index, .. } => {
                index_dependent(index, "el programa hace backups de este índice")
            }
            JobId::Import { index, .. } => {
                index_dependent(index, "la importación escribe en este índice")
            }
            JobId::Restore(id) => {
                let r = self.restore(id).await?;
                index_dependent(
                    &text(&r, "target_index_name").unwrap_or_default(),
                    "la restauración crea este índice",
                )
            }
            JobId::Conversion(id) => {
                let c = self.conversion(id).await?;
                return Ok(DependencyReport {
                    items: vec![
                        index_dependent(
                            &text(&c, "source_index_name").unwrap_or_default(),
                            "la conversión lee los registros de este índice",
                        ),
                        index_dependent(
                            &text(&c, "target_index_name").unwrap_or_default(),
                            "la conversión crea este índice",
                        ),
                    ],
                    ..Default::default()
                });
            }
        };
        Ok(DependencyReport {
            items: vec![item],
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::mock::{self, Mock};
    use dbine_driver::{kinds, Error, JobOutcome, ObjectRef};

    const SCHEDULE: &str = r#"{"schedule_id":"e88f7273-42aa","name":"daily-compliance","index_id":"i1","project_id":"p1","schedule_type":"time-based","frequency":"daily","retention_expire_after_days":90,"enabled":true,"next_scheduled_run":"2026-11-30 06:00:00 +0000","created_at":"2026-04-02 18:22:56 +0000"}"#;
    const OFF: &str = r#"{"schedule_id":"s-off","name":"monthly","index_id":"i1","project_id":"p1","schedule_type":"time-based","frequency":"monthly","retention_expire_after_days":365,"enabled":false,"next_scheduled_run":null,"created_at":"2026-04-02 18:22:56 +0000"}"#;
    const HISTORY: &str = r#"{"data":[
      {"backup_id":"next","source_index_id":"i1","source_index_name":"movies","name":"daily-20261130","status":"Scheduled","cloud":"aws","region":"us-east-1","dimension":3,"metric":"cosine","record_count":0,"namespace_count":0,"size_bytes":0,"created_at":"2026-11-29 06:00:00 +0000","scheduled_execution_at":"2026-11-30 06:00:00 +0000"},
      {"backup_id":"b29","source_index_id":"i1","source_index_name":"movies","name":"daily-20261129","status":"Ready","cloud":"aws","region":"us-east-1","dimension":3,"metric":"cosine","record_count":1200,"namespace_count":2,"size_bytes":4096,"created_at":"2026-11-29 06:00:00 +0000"},
      {"backup_id":"b28","source_index_id":"i1","source_index_name":"movies","name":"daily-20261128","status":"Failed","cloud":"aws","region":"us-east-1","dimension":3,"metric":"cosine","record_count":0,"namespace_count":0,"size_bytes":0,"created_at":"2026-11-28 06:00:00 +0000"}
    ]}"#;
    const IMPORTS: &str = r#"{"data":[
      {"id":"101","uri":"s3://bucket/movies/","status":"InProgress","createdAt":"2026-11-29T10:00:00Z","percentComplete":42.5,"recordsImported":4200},
      {"id":"100","uri":"s3://bucket/old/","status":"Failed","createdAt":"2026-11-28T10:00:00Z","finishedAt":"2026-11-28T10:01:30Z","percentComplete":10,"recordsImported":0,"error":"access denied"}
    ]}"#;
    const RESTORES: &str = r#"{"data":[
      {"restore_job_id":"r1","backup_id":"b29","target_index_name":"movies-restored","target_index_id":"i9","status":"Completed","created_at":"2026-11-29T07:00:00Z","completed_at":"2026-11-29T07:02:00Z","percent_complete":100},
      {"restore_job_id":"r2","backup_id":"b29","target_index_name":"movies-again","target_index_id":"i10","status":"Pending","created_at":"2026-11-29T08:00:00Z","percent_complete":0}
    ]}"#;

    async fn stand_in() -> Mock {
        mock::serve(|host, r| {
            let ok = |b: &str| (200, b.to_string());
            match (r.method.as_str(), r.path.as_str()) {
                ("GET", "/indexes") => ok(&format!(
                    r#"{{"indexes":[{},{}]}}"#,
                    mock::serverless("movies", host),
                    mock::pod("films", host)
                )),
                ("GET", "/indexes/movies") => ok(&mock::serverless("movies", host)),
                ("GET", "/indexes/movies/backup-schedules?limit=100") => {
                    ok(&format!(r#"{{"data":[{SCHEDULE},{OFF}]}}"#))
                }
                ("GET", p) if p.starts_with("/backup-schedules/e88f7273-42aa/history") => ok(HISTORY),
                ("GET", p) if p.starts_with("/backup-schedules/s-off/history") => ok(r#"{"data":[]}"#),
                ("GET", "/backup-schedules/e88f7273-42aa") => ok(SCHEDULE),
                ("PATCH", "/backup-schedules/e88f7273-42aa") => ok(SCHEDULE),
                ("GET", "/bulk/imports?limit=100") => ok(IMPORTS),
                ("GET", "/bulk/imports/101") => ok(
                    r#"{"id":"101","uri":"s3://bucket/movies/","status":"InProgress","createdAt":"2026-11-29T10:00:00Z","percentComplete":42.5,"recordsImported":4200}"#,
                ),
                ("DELETE", "/bulk/imports/101") => ok("{}"),
                ("GET", "/restore-jobs?limit=100") => ok(RESTORES),
                ("GET", "/conversion-jobs?limit=100") => ok(r#"{"data":[]}"#),
                ("GET", "/restore-jobs/r1") => ok(
                    r#"{"restore_job_id":"r1","backup_id":"b29","target_index_name":"movies-restored","target_index_id":"i9","status":"Completed","created_at":"2026-11-29T07:00:00Z","completed_at":"2026-11-29T07:02:00Z","percent_complete":100}"#,
                ),
                _ => (404, r#"{"error":{"code":"NOT_FOUND","message":"not here"},"status":404}"#.into()),
            }
        })
        .await
    }

    #[tokio::test]
    async fn the_list_has_the_schedules_the_imports_and_the_restores() {
        let m = stand_in().await;
        let s = m.session(false, None).await;
        let list = s.job_list().await.unwrap();
        let ids: Vec<&str> = list.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "schedule:movies/e88f7273-42aa",
                "schedule:movies/s-off",
                "import:movies/101",
                "import:movies/100",
                "restore:r1",
                "restore:r2"
            ]
        );
        // A pod index has neither schedules nor imports: nothing is asked of it.
        assert!(m.seen().iter().all(|r| !r.path.contains("films")));
        let daily = &list.jobs[0];
        assert_eq!(daily.name, "daily-compliance");
        assert_eq!(daily.kind, super::SCHEDULE_KIND);
        assert_eq!(daily.group.as_deref(), Some("movies"));
        assert_eq!(daily.schedule.as_deref(), Some("daily"));
        assert!(daily.enabled && daily.can_enable && daily.has_history && daily.has_script);
        assert!(!daily.can_run && !daily.can_stop && !daily.running);
        assert_eq!(daily.next_run.as_deref(), Some("2026-11-30T06:00:00Z"));
        // The last run is the last backup made, not the one planned.
        assert_eq!(daily.last_outcome, Some(JobOutcome::Succeeded));
        assert_eq!(daily.last_started.as_deref(), Some("2026-11-29T06:00:00Z"));
        let off = &list.jobs[1];
        assert!(!off.enabled && off.next_run.is_none() && off.last_outcome.is_none());

        let running = &list.jobs[2];
        assert_eq!(running.kind, super::IMPORT_KIND);
        assert!(running.running && running.can_stop && !running.can_enable && !running.can_run);
        assert_eq!(running.last_outcome, Some(JobOutcome::Running));
        assert_eq!(running.description.as_deref(), Some("s3://bucket/movies/"));
        let failed = &list.jobs[3];
        assert!(!failed.running && !failed.can_stop);
        assert_eq!(failed.last_outcome, Some(JobOutcome::Failed));
        assert_eq!(failed.last_duration_ms, Some(90_000));

        let done = &list.jobs[4];
        assert_eq!(done.kind, super::RESTORE_KIND);
        assert_eq!(done.group.as_deref(), Some("movies-restored"));
        assert_eq!(done.last_outcome, Some(JobOutcome::Succeeded));
        assert_eq!(done.last_duration_ms, Some(120_000));
        assert!(!done.can_stop && !done.can_enable && !done.can_run);
        assert!(list.jobs[5].running);
        assert!(list.notes.is_empty(), "{:?}", list.notes);
        // A read-only connection sees them, without the switches.
        let ro = m.session(true, None).await;
        let list = ro.job_list().await.unwrap();
        assert!(!list.jobs[0].can_enable && !list.jobs[2].can_stop);
    }

    #[tokio::test]
    async fn a_server_without_them_says_why_the_list_is_empty() {
        let m = mock::serve(|host, r| match r.path.as_str() {
            "/indexes" => (
                200,
                format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host)),
            ),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let list = s.job_list().await.unwrap();
        assert!(list.jobs.is_empty());
        assert_eq!(list.notes.len(), 4, "{:?}", list.notes);
    }

    #[tokio::test]
    async fn a_schedules_runs_are_its_backups_and_it_is_switched_on_and_off() {
        let m = stand_in().await;
        let s = m.session(false, None).await;
        let id = "schedule:movies/e88f7273-42aa";
        let runs = s.job_runs_of(id, 10).await.unwrap();
        // The planned one isn't a run yet.
        let got: Vec<(Option<&str>, JobOutcome)> =
            runs.iter().map(|r| (r.id.as_deref(), r.outcome)).collect();
        assert_eq!(
            got,
            [
                (Some("b29"), JobOutcome::Succeeded),
                (Some("b28"), JobOutcome::Failed)
            ]
        );
        assert_eq!(runs[0].started.as_deref(), Some("2026-11-29T06:00:00Z"));
        assert!(runs[0]
            .message
            .as_deref()
            .unwrap()
            .contains("daily-20261129"));
        assert!(
            m.sent("GET", "/backup-schedules/e88f7273-42aa/history?limit=10")
                .len()
                == 1
        );

        let d = s.job_detail_of(id).await.unwrap();
        assert_eq!(d.job.id, id);
        assert_eq!(d.steps.len(), 1);
        assert_eq!(d.steps[0].target.as_deref(), Some("movies"));
        let has = |label: &str, value: &str| {
            d.properties
                .iter()
                .any(|p| p.label == label && p.value == value)
        };
        assert!(has("Retención", "90 días"), "{:?}", d.properties);
        assert!(has("Frecuencia", "daily"));

        s.job_enable(id, false).await.unwrap();
        let patch = m.sent("PATCH", "/backup-schedules/e88f7273-42aa");
        assert_eq!(patch.len(), 1);
        assert_eq!(patch[0].body, r#"{"enabled":false}"#);

        let script = s.job_script_of(id).await.unwrap();
        let (line, body) = script.trim_end().split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/movies/backup-schedules");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"name":"daily-compliance","schedule":{"type":"time-based","frequency":"daily"},"retention":{"expire_after_days":90}}"#
        );
        // It can't be run or stopped on demand, and says why.
        for e in [
            s.job_run(id).await.unwrap_err(),
            s.job_stop(id).await.unwrap_err(),
        ] {
            assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
        }
        // A read-only connection doesn't switch it.
        let ro = m.session(true, None).await;
        assert!(ro.job_enable(id, true).await.is_err());
        assert_eq!(m.sent("PATCH", "/backup-schedules").len(), 1);
    }

    #[tokio::test]
    async fn an_import_is_one_run_and_is_canceled() {
        let m = stand_in().await;
        let s = m.session(false, None).await;
        let id = "import:movies/101";
        let runs = s.job_runs_of(id, 10).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, JobOutcome::Running);
        let d = s.job_detail_of(id).await.unwrap();
        assert!(d
            .properties
            .iter()
            .any(|p| p.label == "Avance" && p.value == "42.5 %"));
        assert!(!d.notes.is_empty());
        assert_eq!(
            s.job_script_of(id).await.unwrap(),
            "POST /indexes/movies/bulk/imports\n{\n  \"uri\": \"s3://bucket/movies/\"\n}\n"
        );
        s.job_stop(id).await.unwrap();
        assert_eq!(m.sent("DELETE", "/bulk/imports/101").len(), 1);
        assert!(matches!(s.job_run(id).await, Err(Error::Unsupported(_))));
        assert!(matches!(
            s.job_enable(id, false).await,
            Err(Error::Unsupported(_))
        ));
        let ro = m.session(true, None).await;
        assert!(ro.job_stop(id).await.is_err());
        assert_eq!(m.sent("DELETE", "/bulk/imports").len(), 1);
    }

    #[tokio::test]
    async fn a_restore_job_and_its_script() {
        let m = stand_in().await;
        let s = m.session(false, None).await;
        let runs = s.job_runs_of("restore:r1", 10).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].duration_ms, Some(120_000));
        let script = s.job_script_of("restore:r1").await.unwrap();
        assert_eq!(
            script,
            "POST /backups/b29/create-index\n{\n  \"name\": \"movies-restored\"\n}\n"
        );
        let refs = s.job_references_of("restore:r1").await.unwrap();
        assert_eq!(refs.items.len(), 1);
        assert_eq!(refs.items[0].name, "movies-restored");
        for bad in [
            "",
            "schedule:",
            "schedule:movies",
            "import:a/b/c",
            "restore:a b",
            "other:1",
        ] {
            assert!(s.job_detail_of(bad).await.is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn an_index_is_what_its_schedules_and_imports_work_on() {
        let m = stand_in().await;
        let s = m.session(false, None).await;
        let target = dbine_driver::DependencyTarget {
            object: ObjectRef {
                kind: kinds::COLLECTION.into(),
                schema: None,
                name: "movies".into(),
            },
            column: None,
        };
        let r = s.job_dependents_of(&target).await.unwrap();
        let ids: Vec<&str> = r.jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "schedule:movies/e88f7273-42aa",
                "schedule:movies/s-off",
                "import:movies/101",
                "import:movies/100"
            ]
        );
        let refs = s.job_references_of("schedule:movies/s-off").await.unwrap();
        assert_eq!(refs.items[0].name, "movies");
        assert_eq!(refs.items[0].kind, kinds::COLLECTION);
    }

    const CONVERSION: &str = r#"{"conversion_job_id":"cj1","source_index_name":"movies","source_index_id":"s","target_index_name":"movies-docs","target_index_id":"t","status":"InProgress","error_mode":{"on_error":"continue"},"percent_complete":42.5,"records_converted":425,"records_skipped":3,"error":null,"created_at":"2026-11-29T10:30:00Z","completed_at":null}"#;

    #[tokio::test]
    async fn a_conversion_is_a_job_that_is_canceled_and_scripted() {
        let m = mock::serve(|host, r| {
            let ok = |b: String| (200, b);
            match (r.method.as_str(), r.path.as_str(), r.version.as_str()) {
                ("GET", "/indexes", _) => ok(format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host))),
                ("GET", "/conversion-jobs?limit=100", "2026-07") => ok(format!(r#"{{"data":[{CONVERSION}]}}"#)),
                ("GET", "/conversion-jobs/cj1", "2026-07") => ok(CONVERSION.into()),
                ("POST", "/conversion-jobs/cj1/cancel", "2026-07") => ok("{}".into()),
                ("GET", "/indexes/movies-docs", "2026-07") => ok(format!(
                    r#"{{"name":"movies-docs","host":"{host}","status":{{"ready":false,"state":"Initializing"}},"deployment":{{"deployment_type":"managed","cloud":"aws","region":"us-east-1"}},"schema":{{"fields":{{"values":{{"type":"dense_vector","dimension":3,"metric":"cosine"}}}}}}}}"#
                )),
                _ => (404, r#"{"error":{"code":"NOT_FOUND","message":"no"},"status":404}"#.into()),
            }
        })
        .await;
        let s = m.session(false, None).await;
        let list = s.job_list().await.unwrap();
        let job = list
            .jobs
            .iter()
            .find(|j| j.id == "conversion:cj1")
            .expect("the conversion");
        assert_eq!(job.kind, super::CONVERSION_KIND);
        assert_eq!(job.group.as_deref(), Some("movies-docs"));
        assert!(job.running && job.can_stop && !job.can_run && !job.can_enable);
        let d = s.job_detail_of("conversion:cj1").await.unwrap();
        assert!(d
            .properties
            .iter()
            .any(|p| p.label == "Registros omitidos" && p.value == "3"));
        assert_eq!(s.job_runs_of("conversion:cj1", 5).await.unwrap().len(), 1);
        let script = s.job_script_of("conversion:cj1").await.unwrap();
        let (line, body) = script.trim_end().split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/movies/convert");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"name":"movies-docs","schema":{"fields":{"values":{"type":"dense_vector","dimension":3,"metric":"cosine"}}},"error_mode":{"on_error":"continue"}}"#
        );
        s.job_stop("conversion:cj1").await.unwrap();
        assert_eq!(m.sent("POST", "/conversion-jobs/cj1/cancel").len(), 1);
        let refs = s.job_references_of("conversion:cj1").await.unwrap();
        let names: Vec<&str> = refs.items.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["movies", "movies-docs"]);
        // A process while it runs, canceled the same way.
        let p = s.process_list().await.unwrap();
        assert!(p.iter().any(|p| p.id == "conversion:cj1"));
        s.cancel_process("conversion:cj1").await.unwrap();
        assert_eq!(m.sent("POST", "/conversion-jobs/cj1/cancel").len(), 2);
    }

    #[test]
    fn a_vector_index_converts_into_documents_with_its_vectors_as_fields() {
        let dense =
            crate::index::IndexInfo::parse(&J::parse(&mock::serverless("movies", "h")).unwrap());
        let r = super::convert_request(&dense).unwrap();
        let (line, body) = r.split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/movies/convert");
        assert_eq!(
            J::parse(body).unwrap().compact(),
            r#"{"name":"movies-docs","schema":{"fields":{"values":{"type":"dense_vector","dimension":3,"metric":"cosine"}}},"error_mode":{"on_error":"abort"}}"#
        );
        let hybrid = crate::index::IndexInfo::parse(&J::parse(r#"{"name":"h","host":"x","dimension":4,"metric":"dotproduct","spec":{"serverless":{}},"status":{"ready":true}}"#).unwrap());
        assert!(super::convert_request(&hybrid)
            .unwrap()
            .contains(r#""sparse_values": {"#));
        let pod = crate::index::IndexInfo::parse(&J::parse(&mock::pod("films", "h")).unwrap());
        assert!(super::convert_request(&pod).is_err());
    }
    use dbine_driver_elasticsearch::json::J;
}
