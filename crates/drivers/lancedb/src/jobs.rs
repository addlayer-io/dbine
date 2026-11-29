//! Server jobs (`Session::jobs`): a table's upkeep, LanceDB's optimize
//! actions, as four on-demand jobs per table, id `<kind>:<table>`:
//!
//! - `optimize`: everything (`OPTIMIZE t`): compaction, pruning of the
//!   versions older than 7 days, index updates;
//! - `compact`: small files merged, deleted rows dropped (`… COMPACT`);
//! - `prune`: old versions removed (`… PRUNE OLDER THAN 7 DAYS`); its
//!   schedule is Lance's auto cleanup (`lance.auto_cleanup.*` in the
//!   table's configuration): enabling it sets Lance's defaults (every 20
//!   versions, those older than 14 days), disabling removes them;
//! - `index`: the rows added since an index was built put in it (`… INDEX`).
//!
//! LanceDB has no scheduler (LanceDB Cloud and Enterprise run these on
//! their own); a run is synchronous and can't be stopped. A run's history is
//! the table's versions: a compaction commits a `Rewrite`, an index update a
//! `CreateIndex`; pruning commits nothing, so it has none.

use crate::facts::{operation_text, Facts};
use crate::maint;
use crate::stmt::{MapChange, Optimize, PRUNE_DAYS};
use crate::LanceSession;
use dbine_driver::{
    Confidence, DependencyReport, DependencyTarget, Dependent, Error, JobDependent, JobDetail,
    JobList, JobOutcome, JobRun, JobStep, PropertyInfo, Relation, Result, ServerJob,
};

pub const KIND: &str = "LanceDB";
/// Tables whose jobs are listed, at most.
pub const MAX_TABLES: usize = 100;
/// Versions a job's history reads back, at most.
pub const HISTORY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Optimize,
    Compact,
    Prune,
    Index,
}

pub const KINDS: [Kind; 4] = [Kind::Optimize, Kind::Compact, Kind::Prune, Kind::Index];

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Kind::Optimize => "optimize",
            Kind::Compact => "compact",
            Kind::Prune => "prune",
            Kind::Index => "index",
        }
    }

    fn name(self, table: &str) -> String {
        match self {
            Kind::Optimize => format!("Optimizar {table}"),
            Kind::Compact => format!("Compactar {table}"),
            Kind::Prune => format!("Limpiar versiones viejas de {table}"),
            Kind::Index => format!("Actualizar índices de {table}"),
        }
    }

    fn description(self) -> &'static str {
        match self {
            Kind::Optimize => "Compacta los archivos, borra las versiones de más de 7 días sin etiqueta y suma a los índices las filas nuevas, en ese orden.",
            Kind::Compact => "Une los archivos chicos y reescribe los que tienen filas borradas; los índices siguen sirviendo.",
            Kind::Prune => "Borra las versiones de más de 7 días que no tienen etiqueta, con los archivos que solo ellas usaban.",
            Kind::Index => "Suma a cada índice las filas agregadas después de armarlo, sin armarlo de nuevo.",
        }
    }

    pub fn what(self) -> Optimize {
        match self {
            Kind::Optimize => Optimize::All,
            Kind::Compact => Optimize::Compact,
            Kind::Prune => Optimize::Prune {
                older_than_secs: PRUNE_DAYS * 86_400,
            },
            Kind::Index => Optimize::Index {
                name: None,
                retrain: false,
            },
        }
    }

    pub fn script(self, table: &str) -> String {
        let t = dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, table);
        match self {
            Kind::Optimize => format!("OPTIMIZE {t};"),
            Kind::Compact => format!("OPTIMIZE {t} COMPACT;"),
            Kind::Prune => format!("OPTIMIZE {t} PRUNE OLDER THAN {PRUNE_DAYS} DAYS;"),
            Kind::Index => format!("OPTIMIZE {t} INDEX;"),
        }
    }

    /// The operations its runs commit.
    fn commits(self, op: &str) -> bool {
        match self {
            Kind::Optimize => op == "Rewrite" || op == "CreateIndex",
            Kind::Compact => op == "Rewrite",
            Kind::Index => op == "CreateIndex",
            Kind::Prune => false,
        }
    }
}

pub fn job_id(kind: Kind, table: &str) -> String {
    format!("{}:{table}", kind.id())
}

/// The kind and table of a job's id.
pub fn parse(id: &str) -> Result<(Kind, &str)> {
    let bad = || {
        Error::Query(format!(
            "«{id}» no es un job de LanceDB (optimize, compact, prune o index, dos puntos y la tabla)"
        ))
    };
    let (k, table) = id.split_once(':').ok_or_else(bad)?;
    let kind = KINDS.into_iter().find(|x| x.id() == k).ok_or_else(bad)?;
    if table.is_empty() || table.chars().any(char::is_control) {
        return Err(bad());
    }
    Ok((kind, table))
}

/// The auto cleanup's schedule, when the table's config has it.
fn auto_cleanup(config: &std::collections::HashMap<String, String>) -> Option<String> {
    let every = config.get(maint::AUTO_INTERVAL)?;
    let older = config
        .get(maint::AUTO_OLDER_THAN)
        .map(String::as_str)
        .unwrap_or(maint::AUTO_DEFAULT_OLDER_THAN);
    Some(format!(
        "cada {every} versiones, las de más de {older} (lance.auto_cleanup)"
    ))
}

fn run_of(version: u64, started: &str, op: &str) -> JobRun {
    JobRun {
        id: Some(version.to_string()),
        started: Some(started.to_string()),
        duration_ms: None,
        outcome: JobOutcome::Succeeded,
        trigger: None,
        message: Some(format!("versión {version}: {}", operation_text(op))),
        steps: Vec::new(),
    }
}

/// What the job knows about a table.
struct Table {
    facts: Facts,
    /// `(version, started, operation)`, newest first.
    history: Vec<(u64, String, String)>,
    /// `None`: LanceDB Cloud or Enterprise (no config from the client).
    config: Option<std::collections::HashMap<String, String>>,
}

fn job(kind: Kind, t: &Table, read_only: bool) -> ServerJob {
    let local = t.config.is_some();
    let schedule = match kind {
        Kind::Prune => t.config.as_ref().and_then(auto_cleanup),
        _ => None,
    };
    let last = t
        .history
        .iter()
        .find(|(_, _, op)| kind.commits(op))
        .map(|(v, s, op)| run_of(*v, s, op));
    let name = &t.facts.name;
    ServerJob {
        id: job_id(kind, name),
        name: kind.name(name),
        kind: KIND.into(),
        group: Some(name.clone()),
        description: Some(kind.description().into()),
        owner: None,
        // The others only run on demand: nothing to disable.
        enabled: kind != Kind::Prune || schedule.is_some(),
        schedule,
        running: false,
        last_outcome: last.as_ref().map(|r| r.outcome),
        last_started: last.as_ref().and_then(|r| r.started.clone()),
        last_duration_ms: None,
        next_run: None,
        can_run: !read_only && local,
        can_stop: false,
        can_enable: kind == Kind::Prune && !read_only && local,
        has_history: kind != Kind::Prune,
        has_script: true,
        system: false,
    }
}

fn notes(kind: Kind) -> Vec<String> {
    let mut n = vec![
        "LanceDB no tiene un planificador: esto corre cuando se pide, con «Ejecutar ahora» o la sentencia OPTIMIZE en la consola. LanceDB Cloud y Enterprise lo hacen solos.".to_string(),
        "Una ejecución termina antes de volver y no se puede detener.".to_string(),
    ];
    match kind {
        Kind::Prune => {
            n.push("Su horario es la limpieza automática de Lance (lance.auto_cleanup.interval y lance.auto_cleanup.older_than en la configuración de la tabla): habilitarlo pone las de Lance, cada 20 versiones las de más de 14 días; deshabilitarlo las saca. Las versiones con etiqueta nunca se borran.".into());
            n.push("Una limpieza no hace una versión nueva: no queda historial.".into());
        }
        Kind::Index => n.push("El historial son las versiones que crearon o actualizaron un índice, también las de CREATE INDEX. Para armar un índice de nuevo con todas las filas: OPTIMIZE <tabla> INDEX RETRAIN.".into()),
        _ => n.push("El historial son las versiones que hizo cada ejecución.".into()),
    }
    n
}

impl LanceSession {
    async fn job_table(&self, name: &str) -> Result<Table> {
        let t = self.open(name).await?;
        let facts = crate::facts::of(&t).await?;
        let history = self.history(&t, HISTORY).await.unwrap_or_default();
        let config = match t.as_native() {
            Some(_) => Some(maint::config(&t).await?),
            None => None,
        };
        Ok(Table {
            facts,
            history,
            config,
        })
    }

    pub(crate) async fn job_list(&self) -> Result<JobList> {
        let mut names = self.table_names().await?;
        names.sort_by_key(|n| n.to_lowercase());
        let mut notes = vec!["LanceDB no tiene un planificador: el mantenimiento de cada tabla corre cuando se pide (Ejecutar ahora, u OPTIMIZE en la consola), salvo la limpieza automática de versiones viejas de Lance.".to_string()];
        if names.len() > MAX_TABLES {
            notes.push(format!(
                "Se ven los jobs de las primeras {MAX_TABLES} tablas."
            ));
            names.truncate(MAX_TABLES);
        }
        let mut jobs = Vec::new();
        for n in names {
            let Ok(t) = self.job_table(&n).await else {
                continue;
            };
            jobs.extend(KINDS.iter().map(|k| job(*k, &t, self.read_only)));
        }
        Ok(JobList { jobs, notes })
    }

    pub(crate) async fn job_info(&self, id: &str) -> Result<JobDetail> {
        let (kind, name) = parse(id)?;
        let t = self.job_table(name).await?;
        let f = &t.facts;
        let prop = |label: &str, value: String| PropertyInfo {
            group: "Tabla".into(),
            label: label.into(),
            value,
        };
        let mut properties = vec![
            prop("Filas", f.rows.to_string()),
            prop("Fragmentos", f.fragments.to_string()),
            prop("Fragmentos chicos", f.small_fragments.to_string()),
            prop(
                "Filas borradas",
                f.deleted.map_or("—".into(), |d| d.to_string()),
            ),
            prop("Filas sin indexar", f.unindexed().to_string()),
            prop("Versión", f.version.to_string()),
        ];
        if let Some(c) = &t.config {
            for key in [maint::AUTO_INTERVAL, maint::AUTO_OLDER_THAN] {
                properties.push(PropertyInfo {
                    group: "Limpieza automática".into(),
                    label: key.into(),
                    value: c.get(key).cloned().unwrap_or_else(|| "—".into()),
                });
            }
        }
        Ok(JobDetail {
            job: job(kind, &t, self.read_only),
            steps: vec![JobStep {
                name: "OPTIMIZE".into(),
                kind: Some("LanceDB SQL".into()),
                target: Some(name.to_string()),
                command: Some(kind.script(name)),
            }],
            schedules: Vec::new(),
            properties,
            notes: notes(kind),
        })
    }

    pub(crate) async fn job_history(&self, id: &str, limit: u32) -> Result<Vec<JobRun>> {
        let (kind, name) = parse(id)?;
        let t = self.open(name).await?;
        let limit = limit.min(dbine_driver::jobs::MAX_JOB_RUNS) as usize;
        Ok(self
            .history(&t, HISTORY)
            .await?
            .into_iter()
            .filter(|(_, _, op)| kind.commits(op))
            .take(limit)
            .map(|(v, s, op)| run_of(v, &s, &op))
            .collect())
    }

    pub(crate) async fn job_run(&self, id: &str) -> Result<()> {
        let (kind, name) = parse(id)?;
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se ejecutan jobs.".into(),
            ));
        }
        let t = self.open(name).await?;
        maint::native(
            &t,
            "LanceDB Cloud y Enterprise no dejan optimizar una tabla desde el cliente: lo hace el servicio.",
        )?;
        maint::optimize(&t, &kind.what()).await.map(|_| ())
    }

    pub(crate) async fn job_enable(&self, id: &str, enabled: bool) -> Result<()> {
        let (kind, name) = parse(id)?;
        if kind != Kind::Prune {
            return Err(Error::Unsupported(
                "LanceDB no programa la compactación, la optimización ni los índices: corren cuando se piden (Ejecutar ahora, u OPTIMIZE en la consola). Solo la limpieza de versiones viejas tiene horario, el de Lance.".into(),
            ));
        }
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se cambia la limpieza automática.".into(),
            ));
        }
        let t = self.open(name).await?;
        let change = if enabled {
            let c = maint::config(&t).await?;
            let keep = |k: &str, default: &str| {
                (
                    k.to_string(),
                    c.get(k).cloned().unwrap_or_else(|| default.to_string()),
                )
            };
            MapChange::Set(vec![
                keep(maint::AUTO_INTERVAL, maint::AUTO_DEFAULT_INTERVAL),
                keep(maint::AUTO_OLDER_THAN, maint::AUTO_DEFAULT_OLDER_THAN),
            ])
        } else {
            MapChange::Unset(vec![
                maint::AUTO_INTERVAL.to_string(),
                maint::AUTO_OLDER_THAN.to_string(),
            ])
        };
        maint::change_config(&t, &change).await
    }

    pub(crate) async fn job_text(&self, id: &str) -> Result<String> {
        let (kind, name) = parse(id)?;
        let t = self.open(name).await?;
        Ok(kind.script(t.name()))
    }
}

/// A table's jobs: the upkeep that works on it.
pub fn dependents(target: &DependencyTarget) -> DependencyReport {
    let mut r = DependencyReport::default();
    let o = &target.object;
    if o.kind == dbine_driver::kinds::TABLE && target.column.is_none() {
        for k in KINDS {
            r.jobs.push(JobDependent {
                id: job_id(k, &o.name),
                name: k.name(&o.name),
                kind: KIND.into(),
                group: Some(o.name.clone()),
                steps: vec!["OPTIMIZE".into()],
                confidence: Confidence::Confirmed,
                mentions: Vec::new(),
            });
        }
    }
    r
}

/// What a job works on: its table.
pub fn references(id: &str) -> Result<DependencyReport> {
    let (kind, table) = parse(id)?;
    Ok(DependencyReport {
        items: vec![Dependent {
            kind: dbine_driver::kinds::TABLE.into(),
            schema: None,
            name: table.to_string(),
            parent: None,
            relation: Relation::Code,
            confidence: Confidence::Confirmed,
            detail: Some(format!("{} trabaja sobre esta tabla", kind.script(table))),
            mentions: Vec::new(),
        }],
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_scripts() {
        assert_eq!(parse("compact:docs").unwrap(), (Kind::Compact, "docs"));
        assert_eq!(parse("prune:a:b").unwrap(), (Kind::Prune, "a:b"));
        for bad in ["docs", "vacuum:docs", "index:", ":docs"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Kind::Index.script("My T"), "OPTIMIZE \"My T\" INDEX;");
        // Each script is a statement the console runs.
        for k in KINDS {
            let s = k.script("docs");
            assert_eq!(
                crate::stmt::parse(&s).unwrap(),
                crate::stmt::Stmt::Optimize {
                    table: "docs".into(),
                    what: k.what()
                },
                "{s}"
            );
        }
        let cfg: std::collections::HashMap<String, String> =
            [(maint::AUTO_INTERVAL.to_string(), "5".to_string())]
                .into_iter()
                .collect();
        assert_eq!(
            auto_cleanup(&cfg).as_deref(),
            Some("cada 5 versiones, las de más de 14days (lance.auto_cleanup)")
        );
        assert!(auto_cleanup(&Default::default()).is_none());
    }
}
