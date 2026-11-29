//! `Session::processes` for Milvus: what the server is doing now. Milvus
//! has no list of running requests (its REST API has none, and the
//! management port lists no requests), so the processes are its
//! background work and its clients:
//!
//! - from the REST API: the collections loading, the index builds with
//!   entities pending and the imports in progress;
//! - from the management port: the connected SDK clients
//!   (`_cluster/clients`, idle), the query coordinator's tasks (loads and
//!   balances), the compaction plans, index builds and import tasks in
//!   progress.
//!
//! Nothing can be cancelled from the API.

use crate::jobs::outcome;
use dbine_driver::{JobOutcome, ServerProcess};
use dbine_driver_elasticsearch::json::J;

/// Processes listed, at most.
pub const MAX: usize = 500;

/// What the REST API shows of a collection.
#[derive(Debug, Clone, Default)]
pub struct Busy {
    pub collection: String,
    pub loading: bool,
    /// `(index, pending, total)` of each index with entities pending.
    pub pending: Vec<(String, u64, u64)>,
}

/// What was read.
#[derive(Default)]
pub struct Inputs<'a> {
    pub database: &'a str,
    pub busy: &'a [Busy],
    /// `jobs/import/list`'s records.
    pub imports: &'a [J],
    pub clients: Option<&'a J>,
    pub qc_tasks: Option<&'a J>,
    pub compactions: Option<&'a J>,
    pub builds: Option<&'a J>,
    pub import_tasks: Option<&'a J>,
    /// Collection id → name, to name the management port's tasks.
    pub names: &'a [(String, String)],
}

fn text(v: Option<&J>) -> Option<String> {
    v.map(J::text).filter(|t| !t.is_empty())
}

fn running(state: Option<&J>) -> bool {
    matches!(
        outcome(&state.map(J::text).unwrap_or_default()),
        JobOutcome::Running | JobOutcome::Retrying
    )
}

fn arr(v: Option<&J>) -> &[J] {
    v.and_then(J::as_arr).unwrap_or_default()
}

/// The processes.
pub fn list(i: &Inputs) -> Vec<ServerProcess> {
    let name_of = |id: Option<&J>| {
        let id = id.map(J::text).unwrap_or_default();
        i.names
            .iter()
            .find(|(cid, _)| *cid == id)
            .map(|(_, n)| n.clone())
            .unwrap_or(id)
    };
    let db = || Some(i.database.to_string());
    let mut out = Vec::new();
    for b in i.busy {
        if b.loading {
            out.push(ServerProcess {
                id: format!("load:{}", b.collection),
                status: Some("cargando".into()),
                active: true,
                system: true,
                database: db(),
                command: Some(format!("Carga de {}", b.collection)),
                ..Default::default()
            });
        }
        for (index, pending, total) in &b.pending {
            out.push(ServerProcess {
                id: format!("index:{}:{index}", b.collection),
                status: Some("indexando".into()),
                active: true,
                system: true,
                database: db(),
                command: Some(format!(
                    "Índice {index} de {}: {pending} de {total} entidades pendientes",
                    b.collection
                )),
                ..Default::default()
            });
        }
    }
    for r in i.imports {
        if !running(r.get("state")) {
            continue;
        }
        out.push(ServerProcess {
            id: format!("import:{}", r.get("jobId").map(J::text).unwrap_or_default()),
            status: text(r.get("state")),
            active: true,
            database: db(),
            command: Some(format!(
                "Importación en {} ({} %)",
                r.get("collectionName").map(J::text).unwrap_or_default(),
                r.get("progress").map(J::text).unwrap_or_else(|| "0".into())
            )),
            ..Default::default()
        });
    }
    for c in arr(i.clients) {
        let host = text(c.get("host"));
        let sdk = [text(c.get("sdk_type")), text(c.get("sdk_version"))]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        out.push(ServerProcess {
            id: format!(
                "client:{}:{}",
                host.clone().unwrap_or_default(),
                c.get("local_time").map(J::text).unwrap_or_default()
            ),
            status: Some("conectado".into()),
            active: false,
            user: text(c.get("user")),
            host,
            program: (!sdk.is_empty()).then_some(sdk),
            wait: text(c.at(&["reserved", "last_active_time"]))
                .map(|t| format!("última actividad {t}")),
            ..Default::default()
        });
    }
    for t in arr(i.qc_tasks) {
        let status = t.get("task_status").map(J::text).unwrap_or_default();
        if !matches!(status.as_str(), "started" | "created" | "running") {
            continue;
        }
        out.push(ServerProcess {
            id: format!("qc:{}", t.get("task_name").map(J::text).unwrap_or_default()),
            status: Some(status),
            active: true,
            system: true,
            command: Some(format!(
                "{} de {}: {}",
                t.get("task_type").map(J::text).unwrap_or_default(),
                name_of(t.get("collection_id")),
                arr(t.get("actions"))
                    .iter()
                    .map(J::text)
                    .collect::<Vec<_>>()
                    .join("; ")
            )),
            ..Default::default()
        });
    }
    for t in arr(i.compactions)
        .iter()
        .filter(|t| running(t.get("state")))
    {
        out.push(ServerProcess {
            id: format!(
                "compaction:{}",
                t.get("plan_id").map(J::text).unwrap_or_default()
            ),
            status: text(t.get("state")),
            active: true,
            system: true,
            command: Some(format!(
                "{} de {}: {} segmentos",
                t.get("type").map(J::text).unwrap_or_default(),
                name_of(t.get("collection_id")),
                arr(t.get("input_segments")).len()
            )),
            ..Default::default()
        });
    }
    for t in arr(i.builds)
        .iter()
        .filter(|t| running(t.get("index_state")))
    {
        out.push(ServerProcess {
            id: format!(
                "build:{}",
                t.get("build_id").map(J::text).unwrap_or_default()
            ),
            status: text(t.get("index_state")),
            active: true,
            system: true,
            command: Some(format!(
                "Índice de {}, segmento {}",
                name_of(t.get("collection_id")),
                t.get("segment_id").map(J::text).unwrap_or_default()
            )),
            ..Default::default()
        });
    }
    for t in arr(i.import_tasks)
        .iter()
        .filter(|t| running(t.get("state")))
    {
        out.push(ServerProcess {
            id: format!(
                "import-task:{}",
                t.get("task_id").map(J::text).unwrap_or_default()
            ),
            status: text(t.get("state")),
            active: true,
            system: true,
            command: Some(format!(
                "{} de la importación {} en {}",
                t.get("task_type").map(J::text).unwrap_or_default(),
                t.get("job_id").map(J::text).unwrap_or_default(),
                name_of(t.get("collection_id"))
            )),
            ..Default::default()
        });
    }
    out.truncate(MAX);
    out
}

pub const NO_CANCEL: &str = "Milvus no cancela pedidos ni tareas en curso desde su API: una carga se corta liberando la colección (collections/release); las compactaciones, construcciones de índices e importaciones terminan solas.";

impl crate::MilvusSession {
    pub(crate) async fn process_list(&self) -> dbine_driver::Result<Vec<ServerProcess>> {
        let names = self.collection_names().await?;
        let mut busy = Vec::new();
        let mut ids = Vec::new();
        for n in names.iter().take(crate::jobs::MAX_COLLECTIONS) {
            let Ok(d) = self.data("collections/describe", &crate::named(n)).await else {
                continue;
            };
            if let Some(id) = d.get("collectionID") {
                ids.push((id.text(), n.clone()));
            }
            let loading = d.get("load").and_then(J::as_str) == Some("LoadStateLoading");
            let pending = self
                .indexes(n)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|i| i.pending_rows.unwrap_or(0) > 0)
                .map(|i| {
                    (
                        i.name,
                        i.pending_rows.unwrap_or(0),
                        i.total_rows.unwrap_or(0),
                    )
                })
                .collect::<Vec<_>>();
            if loading || !pending.is_empty() {
                busy.push(Busy {
                    collection: n.clone(),
                    loading,
                    pending,
                });
            }
        }
        let imports = self
            .data("jobs/import/list", &J::Obj(Vec::new()))
            .await
            .ok()
            .and_then(|d| d.get("records").and_then(J::as_arr).map(<[J]>::to_vec))
            .unwrap_or_default();
        let admin = |p: &'static str| async move {
            self.admin.as_ref()?;
            self.admin_json(p).await.ok()
        };
        let clients = admin("_cluster/clients").await;
        let qc = admin("_qc/tasks").await;
        let compactions = admin("_dc/tasks/compaction").await;
        let builds = admin("_dc/tasks/build_index").await;
        let import_tasks = admin("_dc/tasks/import").await;
        Ok(list(&Inputs {
            database: &self.database,
            busy: &busy,
            imports: &imports,
            clients: clients.as_ref(),
            qc_tasks: qc.as_ref(),
            compactions: compactions.as_ref(),
            builds: builds.as_ref(),
            import_tasks: import_tasks.as_ref(),
            names: &ids,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn background_work_and_clients() {
        let busy = vec![Busy {
            collection: "docs".into(),
            loading: true,
            pending: vec![("v_hnsw".into(), 40, 50)],
        }];
        let imports = vec![
            j(r#"{"collectionName":"docs","jobId":"4","progress":40,"state":"Importing"}"#),
            j(r#"{"collectionName":"docs","jobId":"5","progress":100,"state":"Completed"}"#),
        ];
        let clients = j(
            r#"[{"sdk_type":"Python","sdk_version":"2.6.2","local_time":"t1","user":"root","host":"10.0.0.9","reserved":{"last_active_time":"t2"}}]"#,
        );
        let qc = j(
            r#"[{"task_name":"a","collection_id":"77","task_type":"Grow","task_status":"started","actions":["type:Grow node id: 1"]},{"task_name":"b","collection_id":"77","task_type":"Reduce","task_status":"succeed","actions":[]}]"#,
        );
        let comp = j(
            r#"[{"plan_id":"1","collection_id":"77","type":"MixCompaction","state":"executing","input_segments":["a","b"]},{"plan_id":"2","collection_id":"77","state":"cleaned"}]"#,
        );
        let builds = j(
            r#"[{"build_id":"9","collection_id":"77","segment_id":"3","index_state":"InProgress"},{"build_id":"10","collection_id":"88","index_state":"Finished"}]"#,
        );
        let names = vec![("77".to_string(), "docs".to_string())];
        let p = list(&Inputs {
            database: "default",
            busy: &busy,
            imports: &imports,
            clients: Some(&clients),
            qc_tasks: Some(&qc),
            compactions: Some(&comp),
            builds: Some(&builds),
            import_tasks: Some(&J::Null),
            names: &names,
        });
        let ids: Vec<&str> = p.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "load:docs",
                "index:docs:v_hnsw",
                "import:4",
                "client:10.0.0.9:t1",
                "qc:a",
                "compaction:1",
                "build:9"
            ]
        );
        assert!(p[0].active && p[0].system);
        let client = &p[3];
        assert!(!client.active);
        assert_eq!(client.program.as_deref(), Some("Python 2.6.2"));
        assert_eq!(client.user.as_deref(), Some("root"));
        assert_eq!(
            p[4].command.as_deref(),
            Some("Grow de docs: type:Grow node id: 1")
        );
        assert_eq!(
            p[5].command.as_deref(),
            Some("MixCompaction de docs: 2 segmentos")
        );
        assert!(p[1].command.as_deref().unwrap().contains("40 de 50"));
    }
}
