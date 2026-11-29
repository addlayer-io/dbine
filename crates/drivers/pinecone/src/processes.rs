//! The Monitor's process list ([`dbine_driver::Session::processes`]): the
//! work Pinecone is doing now. Pinecone has no sessions or queries to list
//! (each request is on its own), so the processes are its long tasks: the
//! bulk imports and restore jobs in progress, the indexes that aren't ready
//! (being created, scaled or deleted) and the collections being made. Only
//! an import can be canceled (`DELETE /bulk/imports/<id>`).

use crate::index::IndexInfo;
use crate::{jobs, PineconeSession};
use dbine_driver::{Error, JobOutcome, Result, ServerProcess};
use dbine_driver_elasticsearch::json::J;
use std::sync::Arc;

/// What the list is made from.
pub struct Work<'a> {
    pub indexes: &'a [Arc<IndexInfo>],
    /// `(index, an import of GET /bulk/imports)`.
    pub imports: &'a [(String, J)],
    /// The restore jobs (`GET /restore-jobs`).
    pub restores: &'a [J],
    /// `GET /collections`.
    pub collections: Option<&'a J>,
    /// The conversion jobs (`GET /conversion-jobs`).
    pub conversions: &'a [J],
    /// Unix milliseconds.
    pub now: i64,
}

fn text(j: &J, key: &str) -> Option<String> {
    j.get(key)
        .filter(|v| !matches!(v, J::Null))
        .map(J::text)
        .filter(|t| !t.is_empty())
}

fn running(j: &J) -> bool {
    jobs::outcome(&text(j, "status").unwrap_or_default()) == JobOutcome::Running
}

fn since(now: i64, v: Option<&J>) -> Option<u64> {
    let t = jobs::millis(v)?;
    (now >= t).then(|| (now - t) as u64)
}

pub fn rows(w: &Work) -> Vec<ServerProcess> {
    let mut out = Vec::new();
    for (index, i) in w.imports.iter().filter(|(_, i)| running(i)) {
        let uri = text(i, "uri").unwrap_or_default();
        out.push(ServerProcess {
            id: jobs::import_id(index, &text(i, "id").unwrap_or_default()),
            status: text(i, "status"),
            active: true,
            database: Some(index.clone()),
            command: Some("bulk import".into()),
            elapsed_ms: since(w.now, i.get("createdAt")),
            sql: Some(match text(i, "percentComplete") {
                Some(p) => format!("{uri} ({p} %)"),
                None => uri,
            }),
            ..Default::default()
        });
    }
    for r in w.restores.iter().filter(|r| running(r)) {
        out.push(ServerProcess {
            id: jobs::restore_id(&text(r, "restore_job_id").unwrap_or_default()),
            status: text(r, "status"),
            active: true,
            database: text(r, "target_index_name"),
            command: Some("restore".into()),
            elapsed_ms: since(w.now, r.get("created_at")),
            sql: text(r, "backup_id").map(|b| format!("POST /backups/{b}/create-index")),
            ..Default::default()
        });
    }
    for c in w.conversions.iter().filter(|c| running(c)) {
        out.push(ServerProcess {
            id: jobs::conversion_id(&text(c, "conversion_job_id").unwrap_or_default()),
            status: text(c, "status"),
            active: true,
            database: text(c, "target_index_name"),
            command: Some("convert".into()),
            elapsed_ms: since(w.now, c.get("created_at")),
            sql: text(c, "source_index_name").map(|s| format!("POST /indexes/{s}/convert")),
            ..Default::default()
        });
    }
    let mut waiting: Vec<&Arc<IndexInfo>> = w.indexes.iter().filter(|i| !i.ready).collect();
    waiting.sort_by_key(|i| i.name.to_lowercase());
    for i in waiting {
        out.push(ServerProcess {
            id: format!("index:{}", i.name),
            status: Some(i.state.clone()).filter(|s| !s.is_empty()),
            active: true,
            system: true,
            database: Some(i.name.clone()),
            command: Some("index".into()),
            ..Default::default()
        });
    }
    for c in w
        .collections
        .and_then(|c| c.get("collections"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|c| text(c, "status").is_some_and(|s| s != "Ready"))
    {
        out.push(ServerProcess {
            id: format!("collection:{}", text(c, "name").unwrap_or_default()),
            status: text(c, "status"),
            active: true,
            system: true,
            command: Some("collection".into()),
            ..Default::default()
        });
    }
    out
}

impl PineconeSession {
    pub(crate) async fn process_list(&self) -> Result<Vec<ServerProcess>> {
        let indexes = self.list_indexes().await?;
        let mut imports = Vec::new();
        for i in indexes
            .iter()
            .filter(|i| jobs::backupable(i) && i.ready)
            .take(jobs::MAX_INDEXES)
        {
            if let Ok(list) = self.imports_of(i).await {
                imports.extend(list.into_iter().map(|imp| (i.name.clone(), imp)));
            }
        }
        let restores = self.restore_jobs().await.unwrap_or_default();
        let collections = self.control_call("GET", "/collections", None).await.ok();
        let conversions = self.conversions().await.unwrap_or_default();
        Ok(rows(&Work {
            indexes: &indexes,
            imports: &imports,
            restores: &restores,
            collections: collections.as_ref(),
            conversions: &conversions,
            now: chrono::Utc::now().timestamp_millis(),
        }))
    }

    /// Only an import can be canceled.
    pub(crate) async fn cancel_process(&self, id: &str) -> Result<()> {
        match jobs::parse_id(id) {
            Ok(jobs::JobId::Import { .. } | jobs::JobId::Conversion(_)) => self.job_stop(id).await,
            _ => Err(Error::Unsupported(
                "Pinecone cancela solo las importaciones: la creación o el cambio de un índice, las colecciones y las restauraciones terminan solos.".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock;
    use dbine_driver::Error;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn the_work_in_progress() {
        let indexes = vec![
            Arc::new(IndexInfo::parse(&j(
                r#"{"name":"ready","host":"h","dimension":3,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"}}"#,
            ))),
            Arc::new(IndexInfo::parse(&j(
                r#"{"name":"growing","host":"h","dimension":3,"metric":"cosine","spec":{"pod":{}},"status":{"ready":false,"state":"ScalingUpPodSize"}}"#,
            ))),
        ];
        let imports = vec![
            (
                "ready".to_string(),
                j(
                    r#"{"id":"101","uri":"s3://b/x/","status":"InProgress","createdAt":"2026-11-29T10:00:00Z","percentComplete":42.5}"#,
                ),
            ),
            (
                "ready".to_string(),
                j(
                    r#"{"id":"100","uri":"s3://b/y/","status":"Completed","createdAt":"2026-11-28T10:00:00Z"}"#,
                ),
            ),
        ];
        let restores = vec![
            j(
                r#"{"restore_job_id":"r2","backup_id":"b29","target_index_name":"again","status":"Pending","created_at":"2026-11-29T10:00:30Z","percent_complete":0}"#,
            ),
            j(
                r#"{"restore_job_id":"r1","backup_id":"b29","target_index_name":"done","status":"Completed","created_at":"2026-11-29T07:00:00Z"}"#,
            ),
        ];
        let collections = j(
            r#"{"collections":[{"name":"c1","status":"Initializing","environment":"e"},{"name":"c2","status":"Ready","environment":"e"}]}"#,
        );
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:01:00Z")
            .unwrap()
            .timestamp_millis();
        let p = rows(&Work {
            indexes: &indexes,
            imports: &imports,
            restores: &restores,
            collections: Some(&collections),
            conversions: &[],
            now,
        });
        let ids: Vec<&str> = p.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "import:ready/101",
                "restore:r2",
                "index:growing",
                "collection:c1"
            ]
        );
        let imp = &p[0];
        assert!(imp.active && !imp.system);
        assert_eq!(imp.status.as_deref(), Some("InProgress"));
        assert_eq!(imp.database.as_deref(), Some("ready"));
        assert_eq!(imp.elapsed_ms, Some(60_000));
        assert_eq!(imp.sql.as_deref(), Some("s3://b/x/ (42.5 %)"));
        assert_eq!(p[1].elapsed_ms, Some(30_000));
        assert_eq!(p[1].database.as_deref(), Some("again"));
        assert!(p[2].system && p[2].active);
        assert_eq!(p[2].status.as_deref(), Some("ScalingUpPodSize"));
        assert_eq!(p[3].status.as_deref(), Some("Initializing"));
    }

    #[tokio::test]
    async fn only_an_import_is_canceled() {
        let m = mock::serve(|host, r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/indexes") => (200, format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host))),
            ("GET", "/indexes/movies") => (200, mock::serverless("movies", host)),
            ("GET", "/bulk/imports?limit=100") => (
                200,
                r#"{"data":[{"id":"101","uri":"s3://b/x/","status":"Pending","createdAt":"2026-11-29T10:00:00Z"}]}"#.into(),
            ),
            ("DELETE", "/bulk/imports/101") => (200, "{}".into()),
            ("GET", "/restore-jobs?limit=100") => (200, r#"{"data":[]}"#.into()),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let p = s.process_list().await.unwrap();
        assert_eq!(p.len(), 1);
        s.cancel_process("import:movies/101").await.unwrap();
        assert_eq!(m.sent("DELETE", "/bulk/imports/101").len(), 1);
        for id in ["restore:r1", "index:movies", "collection:c1"] {
            assert!(
                matches!(s.cancel_process(id).await, Err(Error::Unsupported(_))),
                "{id}"
            );
        }
    }
}
