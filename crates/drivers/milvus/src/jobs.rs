//! Server jobs ([`dbine_driver::Session::jobs`]): the work Milvus does on
//! each collection of the session's database, as jobs of the server
//! (Milvus has no scheduler):
//!
//! - `load:<c>`, its load in memory: enabled while it's loaded, so
//!   disabling releases it and enabling loads it; "run now" loads it, or
//!   reloads the new segments of a loaded one (`collections/refresh_load`);
//! - `compaction:<c>`: "run now" compacts it (`collections/compact`), and
//!   enabling or disabling sets `collection.autocompaction.enabled`; its
//!   runs are the compaction plans of the management port's
//!   `/api/v1/_dc/tasks/compaction`;
//! - `flush:<c>`: "run now" seals its growing segments
//!   (`collections/flush`);
//! - `indexes:<c>`, the builds of its indexes: Milvus runs them on its own
//!   as segments seal; its runs are the management port's
//!   `/api/v1/_dc/tasks/build_index`;
//! - `import:<job id>`, each bulk import (`jobs/import/list`), with its
//!   files as steps.

use crate::collection::Index;
use crate::{MilvusSession, PREFIX};
use dbine_driver::jobs::MAX_JOB_RUNS;
use dbine_driver::{
    Error, JobDetail, JobList, JobOutcome, JobRun, JobStep, JobStepRun, PropertyInfo, Result,
    ServerJob,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// Collections whose jobs are listed, at most.
pub const MAX_COLLECTIONS: usize = 50;

pub const LOAD: &str = "Carga";
pub const COMPACTION: &str = "Compactación";
pub const FLUSH: &str = "Flush";
pub const INDEXES: &str = "Índices";
pub const IMPORT: &str = "Importación";

/// The property that turns a collection's automatic compaction off.
pub const AUTOCOMPACTION: &str = "collection.autocompaction.enabled";

/// A job's id, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Id<'a> {
    Load(&'a str),
    Compaction(&'a str),
    Flush(&'a str),
    Indexes(&'a str),
    Import(&'a str),
}

impl<'a> Id<'a> {
    pub fn parse(id: &'a str) -> Result<Id<'a>> {
        let bad = || {
            Error::Query(format!(
                "«{id}» no es un job de Milvus (load:, compaction:, flush:, indexes: o import: y su colección o importación)."
            ))
        };
        let (kind, rest) = id.split_once(':').ok_or_else(bad)?;
        if rest.is_empty() || rest.chars().any(char::is_control) {
            return Err(bad());
        }
        Ok(match kind {
            "load" => Id::Load(rest),
            "compaction" => Id::Compaction(rest),
            "flush" => Id::Flush(rest),
            "indexes" => Id::Indexes(rest),
            "import" => Id::Import(rest),
            _ => return Err(bad()),
        })
    }

    fn collection(&self) -> Option<&'a str> {
        match self {
            Id::Load(c) | Id::Compaction(c) | Id::Flush(c) | Id::Indexes(c) => Some(c),
            Id::Import(_) => None,
        }
    }
}

/// A collection as the jobs see it.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub name: String,
    pub id: Option<String>,
    /// `LoadStateLoaded`…
    pub load: String,
    pub autocompaction: bool,
    pub indexes: Vec<Index>,
}

fn base(id: String, name: String, kind: &str, group: &str, description: &str) -> ServerJob {
    ServerJob {
        id,
        name,
        kind: kind.into(),
        group: Some(group.to_string()),
        description: Some(description.into()),
        owner: None,
        enabled: true,
        schedule: None,
        running: false,
        last_outcome: None,
        last_started: None,
        last_duration_ms: None,
        next_run: None,
        can_run: false,
        can_stop: false,
        can_enable: false,
        has_history: false,
        has_script: true,
        system: true,
    }
}

/// A compaction plan's or index build's state as an outcome.
pub fn outcome(state: &str) -> JobOutcome {
    match state.to_ascii_lowercase().as_str() {
        "completed" | "cleaned" | "finished" => JobOutcome::Succeeded,
        "failed" | "timeout" => JobOutcome::Failed,
        "executing" | "pipelining" | "analyzing" | "indexing" | "meta_saved" | "inprogress"
        | "unissued" | "pending" | "preimporting" | "importing" | "sorting" | "indexbuilding" => {
            JobOutcome::Running
        }
        "retry" => JobOutcome::Retrying,
        _ => JobOutcome::Unknown,
    }
}

/// `2026-11-29 07:10:04` or `2026-11-29T07:10:44Z` → Unix milliseconds.
fn when(t: Option<&J>) -> Option<i64> {
    let t = t?.as_str()?;
    crate::monitor::node_time(&t.replace('T', " ").replace('Z', ""))
}

fn duration(start: Option<&J>, end: Option<&J>) -> Option<u64> {
    let (s, e) = (when(start)?, when(end)?);
    Some((e - s).max(0) as u64)
}

fn text(v: Option<&J>) -> Option<String> {
    v.map(J::text).filter(|t| !t.is_empty())
}

/// The compaction plans of collection `id` (`_dc/tasks/compaction`),
/// newest first.
pub fn compaction_runs(tasks: Option<&J>, collection_id: Option<&str>) -> Vec<JobRun> {
    let mut plans: Vec<&J> = tasks
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|t| {
            collection_id
                .is_some_and(|id| t.get("collection_id").map(J::text).as_deref() == Some(id))
        })
        .collect();
    plans.sort_by_key(|t| std::cmp::Reverse(when(t.get("start_time"))));
    plans
        .into_iter()
        .map(|t| {
            let state = t.get("state").map(J::text).unwrap_or_default();
            let mut message = format!(
                "{}: {} segmentos → {}, {} entidades",
                t.get("type").map(J::text).unwrap_or_default(),
                t.get("input_segments")
                    .and_then(J::as_arr)
                    .map_or(0, <[J]>::len),
                t.get("result_segments")
                    .and_then(J::as_arr)
                    .map_or(0, <[J]>::len),
                t.get("total_rows").map(J::text).unwrap_or_default()
            );
            if let Some(why) = text(t.get("fail_reason")) {
                // The server's reason on a line of its own.
                message.push_str(&format!("\nMotivo: {why}"));
            }
            JobRun {
                id: text(t.get("plan_id")),
                started: text(t.get("start_time")),
                duration_ms: duration(t.get("start_time"), t.get("end_time")),
                outcome: outcome(&state),
                trigger: None,
                message: Some(message),
                steps: Vec::new(),
            }
        })
        .collect()
}

/// The index builds of collection `id` (`_dc/tasks/build_index`), one per
/// segment, newest first; `names`: index id → its name.
pub fn index_runs(tasks: Option<&J>, collection_id: Option<&str>) -> Vec<JobRun> {
    let mut builds: Vec<&J> = tasks
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|t| {
            collection_id
                .is_some_and(|id| t.get("collection_id").map(J::text).as_deref() == Some(id))
        })
        .collect();
    builds.sort_by_key(|t| std::cmp::Reverse(when(t.get("create_time"))));
    builds
        .into_iter()
        .map(|t| {
            let state = t.get("index_state").map(J::text).unwrap_or_default();
            let mut message = format!(
                "segmento {}: {state}, {} bytes",
                t.get("segment_id").map(J::text).unwrap_or_default(),
                t.get("index_size").map(J::text).unwrap_or_default()
            );
            if let Some(why) =
                text(t.get("fail_reason")).filter(|r| !r.starts_with("fake finished"))
            {
                // The server's reason on a line of its own.
                message.push_str(&format!("\nMotivo: {why}"));
            }
            JobRun {
                id: text(t.get("build_id")),
                started: text(t.get("create_time")),
                duration_ms: duration(t.get("create_time"), t.get("finished_time")),
                outcome: outcome(&state),
                trigger: None,
                message: Some(message),
                steps: Vec::new(),
            }
        })
        .collect()
}

/// An import as a run: `d`, its `jobs/import/describe` data.
pub fn import_run(d: &J) -> JobRun {
    let state = d.get("state").map(J::text).unwrap_or_default();
    let mut message = format!(
        "{} de {} entidades importadas ({} %)",
        d.get("importedRows")
            .map(J::text)
            .unwrap_or_else(|| "0".into()),
        d.get("totalRows")
            .map(J::text)
            .unwrap_or_else(|| "?".into()),
        d.get("progress").map(J::text).unwrap_or_else(|| "0".into())
    );
    if let Some(why) = text(d.get("reason")) {
        message.push_str(&format!("\nMotivo: {why}"));
    }
    JobRun {
        id: text(d.get("jobId")),
        started: text(d.get("createTime")),
        duration_ms: duration(d.get("createTime"), d.get("completeTime")),
        outcome: outcome(&state),
        trigger: None,
        message: Some(message),
        steps: d
            .get("details")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(|f| JobStepRun {
                name: f.get("fileName").map(J::text).unwrap_or_default(),
                outcome: outcome(&f.get("state").map(J::text).unwrap_or_default()),
                started: None,
                duration_ms: None,
                message: Some(format!(
                    "{} de {} entidades",
                    f.get("importedRows")
                        .map(J::text)
                        .unwrap_or_else(|| "0".into()),
                    f.get("totalRows")
                        .map(J::text)
                        .unwrap_or_else(|| "?".into())
                ))
                .map(|m| match text(f.get("reason")) {
                    Some(why) => format!("{m}: {why}"),
                    None => m,
                }),
            })
            .collect(),
    }
}

fn last(job: &mut ServerJob, runs: &[JobRun]) {
    if let Some(r) = runs.first() {
        job.last_outcome = Some(r.outcome);
        job.last_started = r.started.clone();
        job.last_duration_ms = r.duration_ms;
        job.running |= r.outcome == JobOutcome::Running;
    }
}

/// The four jobs of a collection. `compactions` and `builds`: the
/// management port's task lists (`None` without it).
pub fn collection_jobs(
    c: &Facts,
    compactions: Option<&J>,
    builds: Option<&J>,
    read_only: bool,
) -> Vec<ServerJob> {
    let n = &c.name;
    let loaded = matches!(c.load.as_str(), "LoadStateLoaded" | "LoadStateLoading");
    let mut load = base(
        format!("load:{n}"),
        job_name("load", n),
        LOAD,
        n,
        "Milvus consulta y busca solo en colecciones cargadas. Habilitarla la carga; deshabilitarla la libera de la memoria; ejecutarla carga los segmentos nuevos de una colección ya cargada.",
    );
    load.enabled = loaded;
    load.running = c.load == "LoadStateLoading";
    load.last_outcome = match c.load.as_str() {
        "LoadStateLoaded" => Some(JobOutcome::Succeeded),
        "LoadStateLoading" => Some(JobOutcome::Running),
        _ => None,
    };
    load.can_run = !read_only;
    load.can_enable = !read_only;

    let mut compaction = base(
        format!("compaction:{n}"),
        job_name("compaction", n),
        COMPACTION,
        n,
        "Une segmentos chicos y quita del disco las entidades borradas. Milvus la corre sola; ejecutarla la pide ahora.",
    );
    compaction.enabled = c.autocompaction;
    compaction.can_run = !read_only;
    compaction.can_enable = !read_only;
    compaction.has_history = compactions.is_some();
    last(
        &mut compaction,
        &compaction_runs(compactions, c.id.as_deref()),
    );

    let mut flush = base(
        format!("flush:{n}"),
        job_name("flush", n),
        FLUSH,
        n,
        "Sella los segmentos que están creciendo y los guarda, para que se indexen y las búsquedas no los recorran a fuerza bruta. Milvus lo hace solo cada tanto.",
    );
    flush.can_run = !read_only;

    let mut indexes = base(
        format!("indexes:{n}"),
        job_name("indexes", n),
        INDEXES,
        n,
        "Milvus arma el índice de cada segmento sellado, solo. Este job muestra cómo va y sus construcciones.",
    );
    indexes.has_history = builds.is_some();
    indexes.running = c
        .indexes
        .iter()
        .any(|i| i.state == "InProgress" || i.pending_rows.unwrap_or(0) > 0);
    if c.indexes.iter().any(|i| i.state == "Failed") {
        indexes.last_outcome = Some(JobOutcome::Failed);
    } else if indexes.running {
        indexes.last_outcome = Some(JobOutcome::Running);
    } else if !c.indexes.is_empty() {
        indexes.last_outcome = Some(JobOutcome::Succeeded);
    }
    let runs = index_runs(builds, c.id.as_deref());
    if let Some(r) = runs.first() {
        indexes.last_started = r.started.clone();
        indexes.last_duration_ms = r.duration_ms;
    }
    vec![load, compaction, flush, indexes]
}

/// An import of `jobs/import/list` as a job.
pub fn import_job(record: &J) -> ServerJob {
    let id = record.get("jobId").map(J::text).unwrap_or_default();
    let collection = record
        .get("collectionName")
        .map(J::text)
        .unwrap_or_default();
    let state = record.get("state").map(J::text).unwrap_or_default();
    let mut j = base(
        format!("import:{id}"),
        format!("Importación {id} en {collection}"),
        IMPORT,
        &collection,
        "Una carga masiva de archivos (jobs/import/create).",
    );
    j.system = false;
    j.has_script = false;
    j.has_history = true;
    j.running = outcome(&state) == JobOutcome::Running;
    j.last_outcome = Some(outcome(&state));
    j
}

fn request(endpoint: &str, body: Obj) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", J::Obj(body).pretty())
}

fn named(c: &str) -> Obj {
    vec![("collectionName".into(), J::Str(c.into()))]
}

/// The request a job's "script" is.
pub fn script(id: &Id, indexes: &[Index]) -> Result<String> {
    Ok(match id {
        Id::Load(c) => request("collections/load", named(c)),
        Id::Compaction(c) => request("collections/compact", named(c)),
        Id::Flush(c) => request("collections/flush", named(c)),
        Id::Indexes(c) => {
            let entries: Vec<J> = indexes.iter().map(crate::collection::index_json).collect();
            let mut body = named(c);
            body.push(("indexParams".into(), J::Arr(entries)));
            request("indexes/create", body)
        }
        Id::Import(_) => return Err(Error::Unsupported(NO_IMPORT_SCRIPT.into())),
    })
}

pub const NO_IMPORT_SCRIPT: &str = "Una importación no tiene script: es la carga de sus archivos (jobs/import/create con collectionName y files).";
pub const NO_STOP: &str = "Milvus no detiene una carga, una compactación, un flush, una construcción de índices ni una importación en curso. Una colección que se está cargando se puede liberar deshabilitando su carga.";
pub const NO_RUN_INDEXES: &str = "Milvus arma los índices solo, a medida que sella segmentos: para que indexe lo que está creciendo, ejecutá el flush de la colección.";
pub const NO_RUN_IMPORT: &str = "Una importación no se repite: para cargar los archivos de nuevo, creá otra con jobs/import/create.";
pub const NO_ENABLE: &str = "Este job de Milvus no se habilita ni se deshabilita: solo la carga en memoria y la compactación automática.";

/// A collection job's name: a whole message per kind, translated as is.
pub fn job_name(prefix: &str, collection: &str) -> String {
    match prefix {
        "load" => format!("Carga en memoria de {collection}"),
        "compaction" => format!("Compactación de {collection}"),
        "flush" => format!("Flush de {collection}"),
        _ => format!("Construcción de índices de {collection}"),
    }
}

/// The collection a job works on: what depends on a collection.
pub fn dependents(target: &dbine_driver::DependencyTarget) -> dbine_driver::DependencyReport {
    let mut r = dbine_driver::DependencyReport::default();
    let o = &target.object;
    if o.kind == dbine_driver::kinds::COLLECTION && target.column.is_none() {
        for (prefix, kind) in [
            ("load", LOAD),
            ("compaction", COMPACTION),
            ("flush", FLUSH),
            ("indexes", INDEXES),
        ] {
            r.jobs.push(dbine_driver::JobDependent {
                id: format!("{prefix}:{}", o.name),
                name: job_name(prefix, &o.name),
                kind: kind.into(),
                group: Some(o.name.clone()),
                steps: Vec::new(),
                confidence: dbine_driver::Confidence::Confirmed,
                mentions: Vec::new(),
            });
        }
    }
    r
}

/// What a job works on: its collection.
pub fn references(
    id: &str,
    import_collection: Option<String>,
) -> Result<dbine_driver::DependencyReport> {
    let parsed = Id::parse(id)?;
    let Some(c) = parsed
        .collection()
        .map(str::to_string)
        .or(import_collection)
    else {
        return Ok(dbine_driver::DependencyReport::default());
    };
    Ok(dbine_driver::DependencyReport {
        items: vec![dbine_driver::Dependent {
            kind: dbine_driver::kinds::COLLECTION.into(),
            schema: None,
            name: c,
            parent: None,
            relation: dbine_driver::Relation::Code,
            confidence: dbine_driver::Confidence::Confirmed,
            detail: Some("el job trabaja sobre esta colección".into()),
            mentions: Vec::new(),
        }],
        ..Default::default()
    })
}

impl MilvusSession {
    async fn job_facts(&self, name: &str) -> Result<Facts> {
        let d = self
            .data("collections/describe", &crate::named(name))
            .await?;
        let c = crate::collection::Collection::parse(name, &d);
        Ok(Facts {
            name: name.to_string(),
            id: d.get("collectionID").map(J::text),
            autocompaction: !c
                .properties
                .iter()
                .any(|(k, v)| k == AUTOCOMPACTION && v == "false"),
            load: c.load.clone(),
            indexes: self.indexes(name).await.unwrap_or_default(),
        })
    }

    async fn admin_tasks(&self, path: &str) -> Option<J> {
        self.admin.as_ref()?;
        // A list, or `null` when there's none.
        match self.admin_json(path).await {
            Ok(J::Null) => Some(J::Arr(Vec::new())),
            Ok(j) => Some(j),
            Err(_) => None,
        }
    }

    async fn imports(&self) -> Vec<J> {
        self.data("jobs/import/list", &J::Obj(Vec::new()))
            .await
            .ok()
            .and_then(|d| d.get("records").and_then(J::as_arr).map(<[J]>::to_vec))
            .unwrap_or_default()
    }

    pub(crate) async fn job_list(&self) -> Result<JobList> {
        let names = self.collection_names().await?;
        let compactions = self.admin_tasks("_dc/tasks/compaction").await;
        let builds = self.admin_tasks("_dc/tasks/build_index").await;
        let mut out = JobList::default();
        for n in names.iter().take(MAX_COLLECTIONS) {
            let Ok(f) = self.job_facts(n).await else {
                continue;
            };
            out.jobs.extend(collection_jobs(
                &f,
                compactions.as_ref(),
                builds.as_ref(),
                self.read_only,
            ));
        }
        out.jobs.extend(self.imports().await.iter().map(import_job));
        if names.len() > MAX_COLLECTIONS {
            out.notes.push(format!(
                "Se listan los jobs de {MAX_COLLECTIONS} de las {} colecciones.",
                names.len()
            ));
        }
        out.notes.push("Milvus no tiene un planificador: compacta, guarda y arma índices solo. Cada colección muestra su carga en memoria, su compactación, su flush y la construcción de sus índices.".into());
        if self.admin.is_none() {
            out.notes.push("Sin el puerto de administración (9091) en la conexión no hay historial de compactaciones ni de construcción de índices.".into());
        }
        Ok(out)
    }

    pub(crate) async fn job_detail_of(&self, id: &str) -> Result<JobDetail> {
        let parsed = Id::parse(id)?;
        if let Id::Import(job) = parsed {
            let d = self.import_describe(job).await?;
            let record = J::Obj(vec![
                ("jobId".into(), J::Str(job.into())),
                (
                    "collectionName".into(),
                    d.get("collectionName").cloned().unwrap_or(J::Null),
                ),
                ("state".into(), d.get("state").cloned().unwrap_or(J::Null)),
            ]);
            let run = import_run(&d);
            return Ok(JobDetail {
                job: import_job(&record),
                steps: run
                    .steps
                    .iter()
                    .map(|s| JobStep {
                        name: s.name.clone(),
                        kind: Some("archivo".into()),
                        target: d.get("collectionName").map(J::text),
                        command: None,
                    })
                    .collect(),
                schedules: Vec::new(),
                properties: [
                    ("progress", "Progreso (%)"),
                    ("importedRows", "Entidades importadas"),
                    ("totalRows", "Entidades"),
                    ("fileSize", "Bytes"),
                    ("createTime", "Creada"),
                    ("completeTime", "Terminada"),
                ]
                .iter()
                .filter_map(|(k, label)| {
                    d.get(k).map(|v| PropertyInfo {
                        group: String::new(),
                        label: label.to_string(),
                        value: v.text(),
                    })
                })
                .collect(),
                notes: Vec::new(),
            });
        }
        let c = parsed.collection().unwrap_or_default();
        let f = self.job_facts(c).await?;
        let compactions = self.admin_tasks("_dc/tasks/compaction").await;
        let builds = self.admin_tasks("_dc/tasks/build_index").await;
        let jobs = collection_jobs(&f, compactions.as_ref(), builds.as_ref(), self.read_only);
        let job = jobs
            .into_iter()
            .find(|j| j.id == id)
            .ok_or_else(|| Error::Query(format!("No hay un job «{id}».")))?;
        let mut properties = vec![PropertyInfo {
            group: String::new(),
            label: "Colección".into(),
            value: c.to_string(),
        }];
        let mut steps = Vec::new();
        match parsed {
            Id::Load(_) => properties.push(PropertyInfo {
                group: String::new(),
                label: "Estado".into(),
                value: crate::monitor::load_text(&f.load).to_string(),
            }),
            Id::Compaction(_) => properties.push(PropertyInfo {
                group: String::new(),
                label: AUTOCOMPACTION.into(),
                value: f.autocompaction.to_string(),
            }),
            Id::Indexes(_) => {
                for i in &f.indexes {
                    steps.push(JobStep {
                        name: i.name.clone(),
                        kind: Some(i.index_type.clone()),
                        target: Some(i.field.clone()),
                        command: Some(format!(
                            "{} de {} entidades indexadas, {} pendientes, {}{}",
                            i.indexed_rows.unwrap_or(0),
                            i.total_rows.unwrap_or(0),
                            i.pending_rows.unwrap_or(0),
                            i.state,
                            i.fail_reason
                                .as_deref()
                                .map(|r| format!(": {r}"))
                                .unwrap_or_default()
                        )),
                    });
                }
            }
            _ => {}
        }
        Ok(JobDetail {
            job,
            steps,
            schedules: Vec::new(),
            properties,
            notes: vec!["Milvus no tiene horarios: estas tareas corren cuando el servidor lo decide, o cuando se ejecutan desde acá.".into()],
        })
    }

    async fn import_describe(&self, job: &str) -> Result<J> {
        self.data(
            "jobs/import/describe",
            &J::Obj(vec![("jobId".into(), J::Str(job.into()))]),
        )
        .await
    }

    pub(crate) async fn job_runs_of(&self, id: &str, limit: u32) -> Result<Vec<JobRun>> {
        let limit = limit.clamp(1, MAX_JOB_RUNS) as usize;
        let parsed = Id::parse(id)?;
        let runs = match parsed {
            Id::Import(job) => vec![import_run(&self.import_describe(job).await?)],
            Id::Compaction(c) => {
                let f = self.job_facts(c).await?;
                let tasks = self
                    .admin_tasks("_dc/tasks/compaction")
                    .await
                    .ok_or_else(|| Error::Unsupported(crate::admin::MISSING.into()))?;
                compaction_runs(Some(&tasks), f.id.as_deref())
            }
            Id::Indexes(c) => {
                let f = self.job_facts(c).await?;
                let tasks = self
                    .admin_tasks("_dc/tasks/build_index")
                    .await
                    .ok_or_else(|| Error::Unsupported(crate::admin::MISSING.into()))?;
                index_runs(Some(&tasks), f.id.as_deref())
            }
            Id::Load(_) | Id::Flush(_) => {
                return Err(Error::Unsupported(
                    "Milvus no guarda un historial de cargas ni de flush.".into(),
                ))
            }
        };
        Ok(runs.into_iter().take(limit).collect())
    }

    fn job_writes(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden ejecutar ni cambiar los jobs.".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn run_job_of(&self, id: &str) -> Result<()> {
        let parsed = Id::parse(id)?;
        self.job_writes()?;
        match parsed {
            Id::Load(c) => {
                let f = self.job_facts(c).await?;
                let endpoint = if f.load == "LoadStateLoaded" {
                    "collections/refresh_load"
                } else {
                    "collections/load"
                };
                self.post(endpoint, &crate::named(c)).await?;
            }
            Id::Compaction(c) => {
                self.post("collections/compact", &crate::named(c)).await?;
            }
            Id::Flush(c) => {
                self.post("collections/flush", &crate::named(c)).await?;
            }
            Id::Indexes(_) => return Err(Error::Unsupported(NO_RUN_INDEXES.into())),
            Id::Import(_) => return Err(Error::Unsupported(NO_RUN_IMPORT.into())),
        }
        Ok(())
    }

    pub(crate) async fn enable_job_of(&self, id: &str, on: bool) -> Result<()> {
        let parsed = Id::parse(id)?;
        self.job_writes()?;
        match parsed {
            Id::Load(c) => {
                let endpoint = if on {
                    "collections/load"
                } else {
                    "collections/release"
                };
                self.post(endpoint, &crate::named(c)).await?;
            }
            Id::Compaction(c) => {
                let mut body = named(c);
                body.push((
                    "properties".into(),
                    J::Obj(vec![(AUTOCOMPACTION.into(), J::Str(on.to_string()))]),
                ));
                self.post("collections/alter_properties", &J::Obj(body))
                    .await?;
                self.forget_specs();
            }
            _ => return Err(Error::Unsupported(NO_ENABLE.into())),
        }
        Ok(())
    }

    pub(crate) async fn job_script_of(&self, id: &str) -> Result<String> {
        let parsed = Id::parse(id)?;
        let indexes = match parsed {
            Id::Indexes(c) => self.indexes(c).await?,
            _ => Vec::new(),
        };
        script(&parsed, &indexes)
    }

    pub(crate) async fn import_collection(&self, id: &str) -> Option<String> {
        match Id::parse(id).ok()? {
            Id::Import(job) => self
                .import_describe(job)
                .await
                .ok()?
                .get("collectionName")
                .map(J::text),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn ids() {
        assert_eq!(Id::parse("load:docs").unwrap(), Id::Load("docs"));
        assert_eq!(Id::parse("import:4707").unwrap(), Id::Import("4707"));
        assert!(Id::parse("docs").is_err());
        assert!(Id::parse("optimizer:docs").is_err());
        assert!(Id::parse("flush:").is_err());
    }

    const COMPACTIONS: &str = r#"[{"plan_id":"1","collection_id":"77","type":"SortCompaction","state":"cleaned","start_time":"2026-11-29 07:10:04","end_time":"2026-11-29 07:10:05","total_rows":"3000","input_segments":["a"],"result_segments":["b"]},
      {"plan_id":"2","collection_id":"77","type":"MixCompaction","state":"failed","fail_reason":"sin disco","start_time":"2026-11-29 07:10:06","end_time":"2026-11-29 07:10:08","total_rows":"3000","input_segments":["b","c"],"result_segments":[]},
      {"plan_id":"3","collection_id":"88","type":"MixCompaction","state":"executing","start_time":"2026-11-29 07:11:00"}]"#;

    const BUILDS: &str = r#"[{"index_id":"5","collection_id":"77","segment_id":"9","build_id":"10","index_state":"Finished","fail_reason":"fake finished index success","index_size":"509432","create_time":"2026-11-29 06:53:11","finished_time":"2026-11-29 06:53:12"},
      {"index_id":"5","collection_id":"77","segment_id":"11","build_id":"12","index_state":"InProgress","index_size":"0","create_time":"2026-11-29 07:00:00"}]"#;

    #[test]
    fn a_collections_jobs() {
        let f = Facts {
            name: "docs".into(),
            id: Some("77".into()),
            load: "LoadStateLoaded".into(),
            autocompaction: false,
            indexes: vec![Index {
                name: "v".into(),
                state: "Finished".into(),
                pending_rows: Some(0),
                ..Default::default()
            }],
        };
        let (c, b) = (j(COMPACTIONS), j(BUILDS));
        let jobs = collection_jobs(&f, Some(&c), Some(&b), false);
        let ids: Vec<&str> = jobs.iter().map(|j| j.id.as_str()).collect();
        assert_eq!(
            ids,
            ["load:docs", "compaction:docs", "flush:docs", "indexes:docs"]
        );
        let load = &jobs[0];
        assert!(load.enabled && load.can_enable && load.can_run && !load.can_stop);
        assert_eq!(load.last_outcome, Some(JobOutcome::Succeeded));
        let compaction = &jobs[1];
        assert!(!compaction.enabled && compaction.has_history);
        // The newest plan: the failed one.
        assert_eq!(compaction.last_outcome, Some(JobOutcome::Failed));
        assert_eq!(compaction.last_duration_ms, Some(2000));
        assert!(!jobs[2].has_history && jobs[2].can_run);
        assert_eq!(jobs[3].last_outcome, Some(JobOutcome::Succeeded));
        assert!(!jobs[3].can_run);
        // Read only: nothing runs or changes.
        let ro = collection_jobs(&f, None, None, true);
        assert!(ro.iter().all(|j| !j.can_run && !j.can_enable));
        // Without the management port, no history.
        assert!(ro.iter().all(|j| !j.has_history));
    }

    #[test]
    fn runs_of_compactions_builds_and_imports() {
        let c = j(COMPACTIONS);
        let runs = compaction_runs(Some(&c), Some("77"));
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].id.as_deref(), Some("2"));
        // The server's reason on a line of its own.
        assert_eq!(
            runs[0].message.as_deref().unwrap().lines().last(),
            Some("Motivo: sin disco")
        );
        assert_eq!(runs[1].outcome, JobOutcome::Succeeded);
        assert!(compaction_runs(Some(&c), None).is_empty());
        let b = j(BUILDS);
        let runs = index_runs(Some(&b), Some("77"));
        assert_eq!(runs[0].outcome, JobOutcome::Running);
        assert_eq!(runs[1].duration_ms, Some(1000));
        // Milvus's "fake finished" text isn't a reason.
        assert!(!runs[1].message.as_deref().unwrap().contains("fake"));
        let d = j(
            r#"{"collectionName":"docs","completeTime":"2026-11-29T07:10:44Z","createTime":"2026-11-29T07:10:31Z","details":[{"fileName":"[/tmp/rows.json]","importedRows":2,"progress":100,"state":"Completed","totalRows":2}],"importedRows":2,"jobId":"4","progress":100,"state":"Completed","totalRows":2}"#,
        );
        let r = import_run(&d);
        assert_eq!(r.outcome, JobOutcome::Succeeded);
        assert_eq!(r.duration_ms, Some(13_000));
        assert_eq!(r.steps[0].name, "[/tmp/rows.json]");
        assert!(r.message.unwrap().starts_with("2 de 2"));
        let job = import_job(&j(
            r#"{"collectionName":"docs","jobId":"4","progress":40,"state":"Importing"}"#,
        ));
        assert!(job.running && !job.system && !job.can_run);
        assert_eq!(job.id, "import:4");
    }

    #[test]
    fn scripts_and_what_depends() {
        assert_eq!(
            script(&Id::Flush("docs"), &[]).unwrap(),
            "POST /v2/vectordb/collections/flush\n{\n  \"collectionName\": \"docs\"\n}"
        );
        assert!(script(&Id::Import("4"), &[]).is_err());
        let ix = vec![Index {
            name: "v_hnsw".into(),
            field: "v".into(),
            index_type: "HNSW".into(),
            metric: Some("COSINE".into()),
            ..Default::default()
        }];
        let s = script(&Id::Indexes("docs"), &ix).unwrap();
        assert!(
            s.starts_with("POST /v2/vectordb/indexes/create") && s.contains("v_hnsw"),
            "{s}"
        );
        let t = dbine_driver::DependencyTarget {
            object: dbine_driver::ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: "docs".into(),
            },
            column: None,
        };
        let deps = dependents(&t);
        assert_eq!(deps.jobs.len(), 4);
        assert_eq!(deps.jobs[1].name, "Compactación de docs");
        let r = references("compaction:docs", None).unwrap();
        assert_eq!(r.items[0].name, "docs");
        let r = references("import:4", Some("docs".into())).unwrap();
        assert_eq!(r.items[0].name, "docs");
    }
}
