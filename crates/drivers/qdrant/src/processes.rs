//! The process list ([`dbine_driver::Session::processes`]) and aborting a
//! shard transfer ([`dbine_driver::Session::cancel_query`]).
//!
//! Qdrant doesn't list the requests it serves. What it reports running is
//! its own work: each collection's optimizations (`GET
//! /collections/<c>/optimizations`), the snapshots being made or restored
//! and, in a cluster, the shard transfers between nodes (`GET
//! /collections/<c>/cluster`). `/metrics` says which collections have any,
//! so an idle server costs one request. All of them are the server's
//! (`system`). Only a transfer can be stopped from the API (`POST
//! /collections/<c>/cluster` with `abort_transfer`); an optimization or a
//! snapshot runs to its end.

use crate::monitor::{millis, num, progress};
use crate::prom::{self, Sample};
use crate::QdrantSession;
use dbine_driver::{Error, Result, ServerProcess};
use dbine_driver_elasticsearch::json::J;

/// The id of a transfer: `transfer:<collection>:<shard>:<from>:<to>`.
const TRANSFER: &str = "transfer:";

/// The processes from what was read: the running optimizations, the
/// collections with a snapshot being made or restored (`metrics`) and the
/// shard transfers (`(collection, result of GET /collections/<c>/cluster)`).
pub fn rows(
    optimizations: &[(String, J)],
    metrics: &[Sample],
    clusters: &[(String, J)],
    now_ms: i64,
) -> Vec<ServerProcess> {
    let mut out = Vec::new();
    for (collection, o) in optimizations {
        for run in o.get("running").and_then(J::as_arr).unwrap_or_default() {
            let Some(id) = run.get("uuid").and_then(J::as_str) else {
                continue;
            };
            let optimizer = run.get("optimizer").map(J::text).unwrap_or_default();
            let segments = run.get("segments").and_then(J::as_arr).unwrap_or_default();
            let points: f64 = segments
                .iter()
                .filter_map(|s| num(s.get("points_count")))
                .sum();
            let mut what = format!(
                "Optimización {optimizer} de {} segmentos ({points} puntos)",
                segments.len()
            );
            if let Some(p) = progress(run.get("progress")) {
                what.push_str(&format!(": {p:.0} %"));
            }
            out.push(ServerProcess {
                id: id.to_string(),
                status: run.get("status").map(J::text),
                active: true,
                system: true,
                database: Some(collection.clone()),
                command: Some(optimizer).filter(|o| !o.is_empty()),
                elapsed_ms: millis(run.at(&["progress", "started_at"]))
                    .map(|st| (now_ms - st).max(0) as u64),
                sql: Some(what),
                ..Default::default()
            });
        }
    }
    for (metric, prefix, command, what) in [
        (
            "snapshot_creation_running",
            "snapshot:",
            "snapshot",
            "Creando un snapshot",
        ),
        (
            "snapshot_recovery_running",
            "recovery:",
            "recovery",
            "Restaurando desde un snapshot",
        ),
    ] {
        for (collection, n) in prom::by_label(metrics, metric, "id") {
            if n <= 0.0 {
                continue;
            }
            out.push(ServerProcess {
                id: format!("{prefix}{collection}"),
                status: Some("en curso".into()),
                active: true,
                system: true,
                database: Some(collection),
                command: Some(command.into()),
                sql: Some(what.into()),
                ..Default::default()
            });
        }
    }
    for (collection, info) in clusters {
        for t in info
            .get("shard_transfers")
            .and_then(J::as_arr)
            .unwrap_or_default()
        {
            let (Some(shard), Some(from), Some(to)) = (
                t.get("shard_id").and_then(J::as_u64),
                t.get("from").and_then(J::as_u64),
                t.get("to").and_then(J::as_u64),
            ) else {
                continue;
            };
            let sync = t.get("sync").and_then(J::as_bool) == Some(true);
            let method = t.get("method").and_then(J::as_str);
            out.push(ServerProcess {
                id: format!("{TRANSFER}{collection}:{shard}:{from}:{to}"),
                status: t
                    .get("comment")
                    .and_then(J::as_str)
                    .map(str::to_string)
                    .or_else(|| Some("en curso".into())),
                active: true,
                system: true,
                host: Some(format!("{from} → {to}")),
                database: Some(collection.clone()),
                command: Some(match method {
                    Some(m) => format!("transfer ({m})"),
                    None => "transfer".into(),
                }),
                sql: Some(format!(
                    "{} del shard {shard} del nodo {from} al {to}",
                    if sync { "Sincronización" } else { "Traslado" }
                )),
                ..Default::default()
            });
        }
    }
    out
}

/// `transfer:<collection>:<shard>:<from>:<to>` → its parts.
pub fn parse_transfer(id: &str) -> Option<(&str, u64, u64, u64)> {
    let rest = id.trim().strip_prefix(TRANSFER)?;
    let mut parts = rest.rsplitn(4, ':');
    let to = parts.next()?.parse().ok()?;
    let from = parts.next()?.parse().ok()?;
    let shard = parts.next()?.parse().ok()?;
    let collection = parts.next().filter(|c| !c.is_empty())?;
    Some((collection, shard, from, to))
}

/// The request that aborts a transfer.
pub fn abort_body(shard: u64, from: u64, to: u64) -> String {
    format!(
        r#"{{"abort_transfer":{{"shard_id":{shard},"from_peer_id":{from},"to_peer_id":{to}}}}}"#
    )
}

impl QdrantSession {
    pub(crate) async fn process_list(&self) -> Result<Vec<ServerProcess>> {
        let metrics = self.metrics().await?;
        let busy = crate::monitor::optimizing(Some(&metrics), None);
        let optimizations = self.running_optimizations(&busy).await;
        let mut moving: Vec<String> = Vec::new();
        for name in [
            "collection_shard_transfer_incoming",
            "collection_shard_transfer_outgoing",
        ] {
            for (c, n) in prom::by_label(&metrics, name, "id") {
                if n > 0.0 && !moving.contains(&c) {
                    moving.push(c);
                }
            }
        }
        let mut clusters = Vec::new();
        for c in moving.iter().take(crate::monitor::MAX_OPTIMIZING) {
            let path = format!("/collections/{}/cluster", crate::collection::seg(c));
            if let Ok(info) = self.get(&path).await {
                clusters.push((c.clone(), info));
            }
        }
        Ok(rows(
            &optimizations,
            &metrics,
            &clusters,
            crate::monitor::now_ms(),
        ))
    }

    /// Only a shard transfer stops from the API.
    pub(crate) async fn cancel_process(&self, id: &str) -> Result<()> {
        let Some((collection, shard, from, to)) = parse_transfer(id) else {
            return Err(Error::Unsupported(
                "Qdrant no permite detener una optimización ni un snapshot desde la API: corren hasta terminar. Solo se abortan las transferencias de shards."
                    .into(),
            ));
        };
        if self.read_only {
            return Err(Error::Query(
                "Conexión de solo lectura: no se pueden abortar transferencias de shards.".into(),
            ));
        }
        self.call(
            "POST",
            &format!(
                "/collections/{}/cluster",
                crate::collection::seg(collection)
            ),
            Some(&abort_body(shard, from, to)),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn optimizations_snapshots_and_transfers() {
        let opt = [(
            "busy".to_string(),
            j(
                r#"{"running":[{"uuid":"bbc5","optimizer":"indexing","status":"optimizing",
                "segments":[{"uuid":"a","points_count":2000},{"uuid":"b","points_count":1000}],
                "progress":{"name":"Segment Optimizing","started_at":"2026-11-28T21:59:50Z","children":[{"name":"vector_index","done":1500,"total":3000}]}}]}"#,
            ),
        )];
        let m = prom::parse("snapshot_creation_running{id=\"demo\"} 1\nsnapshot_creation_running{id=\"idle\"} 0\nsnapshot_recovery_running{id=\"back\"} 1\n");
        let cl = [(
            "big".to_string(),
            j(
                r#"{"peer_id":1,"shard_transfers":[{"shard_id":3,"from":1,"to":2,"sync":false,"method":"stream_records","comment":"Transferring records (500/1000)"}]}"#,
            ),
        )];
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-28T22:00:00Z")
            .unwrap()
            .timestamp_millis();
        let r = rows(&opt, &m, &cl, now);
        assert_eq!(r.len(), 4, "{r:?}");
        let o = &r[0];
        assert_eq!(o.id, "bbc5");
        assert!(o.active && o.system);
        assert_eq!(o.database.as_deref(), Some("busy"));
        assert_eq!(o.command.as_deref(), Some("indexing"));
        assert_eq!(o.elapsed_ms, Some(10_000));
        assert_eq!(
            o.sql.as_deref(),
            Some("Optimización indexing de 2 segmentos (3000 puntos): 50 %")
        );
        let snap = r.iter().find(|p| p.id == "snapshot:demo").unwrap();
        assert_eq!(snap.command.as_deref(), Some("snapshot"));
        assert!(r.iter().any(|p| p.id == "recovery:back"));
        assert!(!r.iter().any(|p| p.database.as_deref() == Some("idle")));
        let t = r.iter().find(|p| p.id.starts_with(TRANSFER)).unwrap();
        assert_eq!(t.id, "transfer:big:3:1:2");
        assert_eq!(t.status.as_deref(), Some("Transferring records (500/1000)"));
        assert_eq!(t.command.as_deref(), Some("transfer (stream_records)"));
        assert_eq!(t.host.as_deref(), Some("1 → 2"));
    }

    #[test]
    fn a_transfer_id_and_its_abort() {
        assert_eq!(parse_transfer("transfer:big:3:1:2"), Some(("big", 3, 1, 2)));
        // A collection name with colons keeps them.
        assert_eq!(
            parse_transfer("transfer:a:b:0:10:20"),
            Some(("a:b", 0, 10, 20))
        );
        for bad in [
            "bbc5",
            "transfer:big:x:1:2",
            "transfer::1:2:3",
            "transfer:big:1:2",
            "snapshot:demo",
        ] {
            assert_eq!(parse_transfer(bad), None, "{bad}");
        }
        assert_eq!(
            abort_body(3, 1, 2),
            r#"{"abort_transfer":{"shard_id":3,"from_peer_id":1,"to_peer_id":2}}"#
        );
    }
}
