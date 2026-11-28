//! Server jobs ([`dbine_driver::Session::jobs`]): each collection's
//! optimizer, the work Qdrant runs on its own. It has no schedule: it runs
//! when segments need it (deleted points to vacuum, small segments to
//! merge, segments big enough for an HNSW index, a configuration that
//! changed). So each one is a system job, one per collection, id
//! `optimizer:<collection>`:
//!
//! - its runs are the collection's optimizations (`GET
//!   /collections/<c>/optimizations?with=completed`), with their steps;
//!   Qdrant keeps the last ones in memory, until it restarts;
//! - "run now" is the empty `PATCH` of the optimizer, which starts the
//!   pending optimizations (what a grey collection needs);
//! - disabling sets `max_optimization_threads` to 0 (what bulk loads do),
//!   enabling puts it back to `auto`;
//! - a running optimization can't be stopped from the API;
//! - the script is the `PATCH` with the optimizer's settings.

use crate::monitor::{millis, num};
use crate::QdrantSession;
use dbine_driver::jobs::MAX_JOB_RUNS;
use dbine_driver::{
    Error, JobDetail, JobList, JobOutcome, JobRun, JobStep, JobStepRun, PropertyInfo, Result,
    ServerJob,
};
use dbine_driver_elasticsearch::json::J;

/// The kind of the optimizer's jobs.
pub const KIND: &str = "Optimizador";
const PREFIX: &str = "optimizer:";
/// Collections whose optimizer is listed, at most.
pub const MAX_JOBS: usize = 100;

/// The id of a collection's optimizer.
pub fn job_id(collection: &str) -> String {
    format!("{PREFIX}{collection}")
}

/// The collection of an optimizer's id.
pub fn collection_of(id: &str) -> Result<&str> {
    match id.strip_prefix(PREFIX) {
        Some(c) if !c.is_empty() && !c.contains('/') && !c.chars().any(char::is_control) => Ok(c),
        _ => Err(Error::Query(format!(
            "«{id}» no es un optimizador de Qdrant (optimizer:<colección>)"
        ))),
    }
}

fn optimizer_setting(info: &J, key: &str) -> Option<J> {
    info.at(&["config", "optimizer_config", key])
        .filter(|v| !matches!(v, J::Null))
        .cloned()
}

fn enabled(info: &J) -> bool {
    optimizer_setting(info, "max_optimization_threads").and_then(|v| v.as_u64()) != Some(0)
}

fn duration_ms(progress: Option<&J>) -> Option<u64> {
    num(progress?.get("duration_sec")).map(|s| (s * 1000.0).round() as u64)
}

fn outcome(status: Option<&J>) -> (JobOutcome, Option<String>) {
    match status {
        Some(J::Str(s)) if s == "done" => (JobOutcome::Succeeded, None),
        Some(J::Str(s)) if s == "optimizing" => (JobOutcome::Running, None),
        Some(s @ J::Obj(_)) => {
            if let Some(why) = s.get("cancelled") {
                (JobOutcome::Canceled, Some(why.text()))
            } else if let Some(e) = s.get("error") {
                (JobOutcome::Failed, Some(e.text()))
            } else {
                (JobOutcome::Unknown, None)
            }
        }
        _ => (JobOutcome::Unknown, None),
    }
}

fn run_of(o: &J) -> JobRun {
    let progress = o.get("progress");
    let (outcome, why) = outcome(o.get("status"));
    let optimizer = o.get("optimizer").map(J::text).unwrap_or_default();
    let segments = o.get("segments").and_then(J::as_arr).unwrap_or_default();
    let points: f64 = segments
        .iter()
        .filter_map(|s| num(s.get("points_count")))
        .sum();
    let message = match why {
        Some(why) => format!("{optimizer}: {why}"),
        None => format!("{optimizer}: {} segmentos, {points} puntos", segments.len()),
    };
    let steps = progress
        .and_then(|p| p.get("children"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .map(|c| JobStepRun {
            name: c.get("name").map(J::text).unwrap_or_default(),
            outcome: if c.get("finished_at").is_some() || c.get("duration_sec").is_some() {
                JobOutcome::Succeeded
            } else if outcome == JobOutcome::Running {
                JobOutcome::Running
            } else {
                JobOutcome::Unknown
            },
            started: c.get("started_at").and_then(J::as_str).map(str::to_string),
            duration_ms: duration_ms(Some(c)),
            message: None,
        })
        .collect();
    JobRun {
        id: o.get("uuid").and_then(J::as_str).map(str::to_string),
        started: progress
            .and_then(|p| p.get("started_at"))
            .and_then(J::as_str)
            .map(str::to_string),
        duration_ms: duration_ms(progress),
        outcome,
        trigger: None,
        message: Some(message),
        steps,
    }
}

/// The finished optimizations, newest first.
fn finished(optimizations: &J) -> Vec<&J> {
    let mut done: Vec<&J> = optimizations
        .get("completed")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .collect();
    done.sort_by_key(|o| std::cmp::Reverse(millis(o.at(&["progress", "started_at"]))));
    done
}

/// The job of a collection: `info`, its `GET /collections/<c>`;
/// `optimizations`, its `GET …/optimizations?with=completed`.
pub fn job(collection: &str, info: &J, optimizations: Option<&J>, read_only: bool) -> ServerJob {
    let running = optimizations
        .and_then(|o| o.get("running"))
        .and_then(J::as_arr)
        .is_some_and(|r| !r.is_empty());
    let last = optimizations.and_then(|o| finished(o).into_iter().next().map(run_of));
    ServerJob {
        id: job_id(collection),
        name: format!("Optimizador de {collection}"),
        kind: KIND.into(),
        group: Some(collection.to_string()),
        description: Some("Une segmentos, limpia los puntos borrados y arma los índices HNSW y de payload cuando hace falta.".into()),
        owner: None,
        enabled: enabled(info),
        schedule: None,
        running,
        last_outcome: last
            .as_ref()
            .map(|r| r.outcome)
            .or(running.then_some(JobOutcome::Running)),
        last_started: last.as_ref().and_then(|r| r.started.clone()),
        last_duration_ms: last.as_ref().and_then(|r| r.duration_ms),
        next_run: None,
        can_run: !read_only,
        can_stop: false,
        can_enable: !read_only,
        has_history: true,
        has_script: true,
        system: true,
    }
}

/// The runs, newest first: the running optimizations, then the finished.
pub fn runs(optimizations: &J, limit: usize) -> Vec<JobRun> {
    optimizations
        .get("running")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .chain(finished(optimizations))
        .take(limit)
        .map(run_of)
        .collect()
}

/// A setting as text: `auto` when the server leaves it unset.
fn setting_text(info: &J, key: &str) -> String {
    optimizer_setting(info, key)
        .map(|v| v.text())
        .unwrap_or_else(|| "auto".into())
}

/// Everything about a collection's optimizer.
pub fn detail(collection: &str, info: &J, optimizations: Option<&J>, read_only: bool) -> JobDetail {
    let s = |k: &str| setting_text(info, k);
    let step = |name: &str, command: String| JobStep {
        name: name.into(),
        kind: Some("Qdrant".into()),
        target: Some(collection.to_string()),
        command: Some(command),
    };
    let steps = vec![
        step("vacuum", format!(
            "Rehace los segmentos con más de {} de puntos borrados que tengan al menos {} vectores.",
            s("deleted_threshold"),
            s("vacuum_min_vector_number")
        )),
        step("merge", format!(
            "Une segmentos chicos para quedar en {} segmentos (0 = según los núcleos), sin pasar de max_segment_size ({} KB).",
            s("default_segment_number"),
            s("max_segment_size")
        )),
        step("indexing", format!(
            "Arma el índice HNSW y los de payload de los segmentos de más de {} KB, y pasa a disco los de más de memmap_threshold ({} KB).",
            s("indexing_threshold"),
            s("memmap_threshold")
        )),
        step("config_mismatch", "Rehace los segmentos cuya configuración (HNSW, cuantización, on_disk) ya no coincide con la de la colección.".into()),
    ];
    let mut properties: Vec<PropertyInfo> = [
        ("deleted_threshold", "deleted_threshold"),
        ("vacuum_min_vector_number", "vacuum_min_vector_number"),
        ("default_segment_number", "default_segment_number"),
        ("max_segment_size", "max_segment_size (KB)"),
        ("memmap_threshold", "memmap_threshold (KB)"),
        ("indexing_threshold", "indexing_threshold (KB)"),
        ("flush_interval_sec", "flush_interval_sec"),
        ("max_optimization_threads", "max_optimization_threads"),
        ("prevent_unoptimized", "prevent_unoptimized"),
    ]
    .iter()
    .filter(|(k, _)| info.at(&["config", "optimizer_config", k]).is_some())
    .map(|(k, label)| PropertyInfo {
        group: "Configuración".into(),
        label: label.to_string(),
        value: s(k),
    })
    .collect();
    if let Some(summary) = optimizations.and_then(|o| o.get("summary")) {
        for (k, label) in [
            ("queued_optimizations", "Optimizaciones en cola"),
            ("queued_segments", "Segmentos en cola"),
            ("queued_points", "Puntos en cola"),
            ("idle_segments", "Segmentos que no necesitan optimizarse"),
        ] {
            if let Some(v) = summary.get(k) {
                properties.push(PropertyInfo {
                    group: "Cola".into(),
                    label: label.into(),
                    value: v.text(),
                });
            }
        }
    }
    JobDetail {
        job: job(collection, info, optimizations, read_only),
        steps,
        schedules: Vec::new(),
        properties,
        notes: vec![
            "Qdrant optimiza solo, cuando los segmentos lo necesitan: no tiene horario.".into(),
            "«Ejecutar ahora» manda un PATCH vacío del optimizador, que arranca las optimizaciones pendientes. Deshabilitarlo pone max_optimization_threads en 0 (como en una carga masiva) y habilitarlo lo vuelve a auto.".into(),
            "Una optimización en curso no se puede detener desde la API.".into(),
            "Qdrant guarda en memoria las últimas optimizaciones terminadas: el historial se pierde al reiniciar el servidor.".into(),
        ],
    }
}

/// The request that sets the optimizer as it is now.
pub fn script(collection: &str, info: &J) -> String {
    let settings: Vec<(String, J)> = match info.at(&["config", "optimizer_config"]) {
        Some(J::Obj(o)) => o
            .iter()
            .filter(|(_, v)| !matches!(v, J::Null))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let body = J::Obj(vec![("optimizers_config".into(), J::Obj(settings))]);
    format!(
        "PATCH /collections/{}\n{}",
        crate::collection::seg(collection),
        body.pretty()
    )
}

/// The request that turns the optimizer on (`auto` threads) or off (0).
pub fn enable_body(enabled: bool) -> String {
    let threads = if enabled { "\"auto\"" } else { "0" };
    format!(r#"{{"optimizers_config":{{"max_optimization_threads":{threads}}}}}"#)
}

/// The optimizer's steps, by name.
pub const STEPS: [&str; 4] = ["vacuum", "merge", "indexing", "config_mismatch"];

/// The optimizer of `target`, a collection: the job that works on it.
pub fn dependents(target: &dbine_driver::DependencyTarget) -> dbine_driver::DependencyReport {
    let mut r = dbine_driver::DependencyReport::default();
    let o = &target.object;
    if o.kind == dbine_driver::kinds::COLLECTION && target.column.is_none() {
        r.jobs.push(dbine_driver::JobDependent {
            id: job_id(&o.name),
            name: format!("Optimizador de {}", o.name),
            kind: KIND.into(),
            group: Some(o.name.clone()),
            steps: STEPS.iter().map(|s| s.to_string()).collect(),
            confidence: dbine_driver::Confidence::Confirmed,
            mentions: Vec::new(),
        });
    }
    r
}

/// What an optimizer works on: its collection.
pub fn references(id: &str) -> Result<dbine_driver::DependencyReport> {
    let c = collection_of(id)?;
    Ok(dbine_driver::DependencyReport {
        items: vec![dbine_driver::Dependent {
            kind: dbine_driver::kinds::COLLECTION.into(),
            schema: None,
            name: c.to_string(),
            parent: None,
            relation: dbine_driver::Relation::Code,
            confidence: dbine_driver::Confidence::Confirmed,
            detail: Some("el optimizador trabaja sobre esta colección".into()),
            mentions: Vec::new(),
        }],
        ..Default::default()
    })
}

impl QdrantSession {
    async fn optimizations_of(&self, collection: &str, completed: usize) -> Result<J> {
        self.get(&format!(
            "/collections/{}/optimizations?with=completed&completed_limit={completed}",
            crate::collection::seg(collection)
        ))
        .await
    }

    pub(crate) async fn job_list(&self) -> Result<JobList> {
        let list = self.get("/collections").await?;
        let mut names: Vec<String> = list
            .get("collections")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|c| c.get("name").map(J::text))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        let mut out = JobList::default();
        for n in names.iter().take(MAX_JOBS) {
            let Ok(info) = self.collection_info(n).await else {
                continue;
            };
            let optimizations = self.optimizations_of(n, 1).await.ok();
            out.jobs
                .push(job(n, &info, optimizations.as_ref(), self.read_only));
        }
        if names.len() > MAX_JOBS {
            out.notes.push(format!(
                "Se listan los optimizadores de {MAX_JOBS} de las {} colecciones.",
                names.len()
            ));
        }
        Ok(out)
    }

    pub(crate) async fn optimizer_detail(&self, id: &str) -> Result<JobDetail> {
        let c = collection_of(id)?;
        let info = self.collection_info(c).await?;
        let optimizations = self.optimizations_of(c, 1).await.ok();
        Ok(detail(c, &info, optimizations.as_ref(), self.read_only))
    }

    pub(crate) async fn optimizer_runs(&self, id: &str, limit: u32) -> Result<Vec<JobRun>> {
        let c = collection_of(id)?;
        let limit = limit.clamp(1, MAX_JOB_RUNS) as usize;
        Ok(runs(&self.optimizations_of(c, limit).await?, limit))
    }

    /// `refusal` is the whole sentence, so each one is translated as is.
    fn writable(&self, refusal: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(refusal.into()));
        }
        Ok(())
    }

    pub(crate) async fn optimizer_run(&self, id: &str) -> Result<()> {
        let c = collection_of(id)?;
        self.writable("Conexión de solo lectura: no se puede arrancar el optimizador.")?;
        self.call(
            "PATCH",
            &format!("/collections/{}", crate::collection::seg(c)),
            Some(r#"{"optimizers_config":{}}"#),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn optimizer_enable(&self, id: &str, on: bool) -> Result<()> {
        let c = collection_of(id)?;
        self.writable(if on {
            "Conexión de solo lectura: no se puede habilitar el optimizador."
        } else {
            "Conexión de solo lectura: no se puede deshabilitar el optimizador."
        })?;
        self.call(
            "PATCH",
            &format!("/collections/{}", crate::collection::seg(c)),
            Some(&enable_body(on)),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn optimizer_script(&self, id: &str) -> Result<String> {
        let c = collection_of(id)?;
        Ok(script(c, &self.collection_info(c).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const INFO: &str = r#"{"status":"green","points_count":20,"config":{"optimizer_config":{"deleted_threshold":0.2,"vacuum_min_vector_number":1000,"default_segment_number":2,"max_segment_size":null,"memmap_threshold":null,"indexing_threshold":100,"flush_interval_sec":5,"max_optimization_threads":null}}}"#;

    const OPTIMIZATIONS: &str = r#"{"summary":{"queued_optimizations":1,"queued_segments":2,"queued_points":4000,"idle_segments":1},
      "running":[{"uuid":"r1","optimizer":"indexing","status":"optimizing","segments":[{"uuid":"a","points_count":10}],"progress":{"name":"Segment Optimizing","started_at":"2026-11-28T22:00:05Z"}}],
      "completed":[
        {"uuid":"c1","optimizer":"merge","status":"done","segments":[{"uuid":"x","points_count":4000},{"uuid":"y","points_count":16000}],
         "progress":{"name":"Segment Optimizing","started_at":"2026-11-28T21:52:55.431Z","finished_at":"2026-11-28T21:52:55.553Z","duration_sec":0.122,
           "children":[{"name":"copy_data","started_at":"2026-11-28T21:52:55.444Z","finished_at":"2026-11-28T21:52:55.465Z","duration_sec":0.0205},{"name":"vector_index","started_at":"2026-11-28T21:52:55.478Z","duration_sec":0.068}]}},
        {"uuid":"c0","optimizer":"indexing","status":{"cancelled":"collection updated"},"segments":[],"progress":{"name":"Segment Optimizing","started_at":"2026-11-28T21:50:00Z","duration_sec":1.5}},
        {"uuid":"c2","optimizer":"vacuum","status":{"error":"No space left"},"segments":[],"progress":{"name":"Segment Optimizing","started_at":"2026-11-28T21:55:00Z","duration_sec":0.5}}]}"#;

    #[test]
    fn ids() {
        assert_eq!(job_id("demo"), "optimizer:demo");
        assert_eq!(collection_of("optimizer:demo").unwrap(), "demo");
        for bad in [
            "demo",
            "optimizer:",
            "optimizer:a/b",
            "optimizer:a\nb",
            "pg_cron:1",
        ] {
            assert!(collection_of(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_job_per_collection() {
        let j1 = job("demo", &j(INFO), Some(&j(OPTIMIZATIONS)), false);
        assert_eq!(j1.id, "optimizer:demo");
        assert_eq!(j1.kind, KIND);
        assert_eq!(j1.group.as_deref(), Some("demo"));
        assert!(j1.enabled && j1.running && j1.system);
        assert!(j1.can_run && j1.can_enable && !j1.can_stop && j1.has_history && j1.has_script);
        assert_eq!(j1.schedule, None);
        // The last finished run: the newest one, which failed.
        assert_eq!(j1.last_outcome, Some(JobOutcome::Failed));
        assert_eq!(j1.last_started.as_deref(), Some("2026-11-28T21:55:00Z"));
        assert_eq!(j1.last_duration_ms, Some(500));
        // Off, and on a read-only connection nothing can be changed.
        let off = j(&INFO.replace(
            "\"max_optimization_threads\":null",
            "\"max_optimization_threads\":0",
        ));
        let j2 = job("demo", &off, None, true);
        assert!(!j2.enabled && !j2.running && !j2.can_run && !j2.can_enable);
        assert_eq!(j2.last_outcome, None);
    }

    #[test]
    fn runs_newest_first_with_their_steps() {
        let r = runs(&j(OPTIMIZATIONS), 10);
        let ids: Vec<&str> = r.iter().map(|x| x.id.as_deref().unwrap()).collect();
        assert_eq!(ids, ["r1", "c2", "c1", "c0"]);
        assert_eq!(r[0].outcome, JobOutcome::Running);
        assert_eq!(r[1].outcome, JobOutcome::Failed);
        assert_eq!(r[1].message.as_deref(), Some("vacuum: No space left"));
        let merge = &r[2];
        assert_eq!(merge.outcome, JobOutcome::Succeeded);
        assert_eq!(merge.duration_ms, Some(122));
        assert_eq!(
            merge.message.as_deref(),
            Some("merge: 2 segmentos, 20000 puntos")
        );
        assert_eq!(merge.steps.len(), 2);
        assert_eq!(merge.steps[0].name, "copy_data");
        assert_eq!(merge.steps[0].outcome, JobOutcome::Succeeded);
        assert_eq!(merge.steps[0].duration_ms, Some(21));
        assert_eq!(r[3].outcome, JobOutcome::Canceled);
        assert_eq!(
            r[3].message.as_deref(),
            Some("indexing: collection updated")
        );
        assert_eq!(runs(&j(OPTIMIZATIONS), 2).len(), 2);
    }

    #[test]
    fn the_detail_and_the_script() {
        let d = detail("demo", &j(INFO), Some(&j(OPTIMIZATIONS)), false);
        assert_eq!(d.job.id, "optimizer:demo");
        let steps: Vec<&str> = d.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(steps, ["vacuum", "merge", "indexing", "config_mismatch"]);
        assert!(
            d.steps[2].command.as_deref().unwrap().contains("100"),
            "{:?}",
            d.steps[2]
        );
        let prop = |l: &str| {
            d.properties
                .iter()
                .find(|p| p.label == l)
                .map(|p| p.value.as_str())
        };
        assert_eq!(prop("indexing_threshold (KB)"), Some("100"));
        assert_eq!(prop("max_optimization_threads"), Some("auto"));
        assert_eq!(prop("Optimizaciones en cola"), Some("1"));
        assert!(!d.notes.is_empty());
        let s = script("my demo", &j(INFO));
        assert!(
            s.starts_with("PATCH /collections/my%20demo\n{\n  \"optimizers_config\": {\n"),
            "{s}"
        );
        assert!(s.contains("\"indexing_threshold\": 100"), "{s}");
        assert!(!s.contains("null"), "{s}");
        assert_eq!(
            enable_body(false),
            r#"{"optimizers_config":{"max_optimization_threads":0}}"#
        );
        assert_eq!(
            enable_body(true),
            r#"{"optimizers_config":{"max_optimization_threads":"auto"}}"#
        );
    }

    #[test]
    fn the_optimizer_works_on_its_collection() {
        let target = |kind: &str, column: Option<&str>| dbine_driver::DependencyTarget {
            object: dbine_driver::ObjectRef {
                kind: kind.into(),
                schema: None,
                name: "demo".into(),
            },
            column: column.map(str::to_string),
        };
        let r = dependents(&target("collection", None));
        assert_eq!(r.jobs.len(), 1);
        assert_eq!(r.jobs[0].id, "optimizer:demo");
        assert_eq!(r.jobs[0].steps, STEPS);
        assert!(dependents(&target("alias", None)).jobs.is_empty());
        assert!(dependents(&target("collection", Some("city")))
            .jobs
            .is_empty());
        let r = references("optimizer:demo").unwrap();
        assert_eq!(
            (r.items[0].kind.as_str(), r.items[0].name.as_str()),
            ("collection", "demo")
        );
        assert!(references("x").is_err());
    }
}
