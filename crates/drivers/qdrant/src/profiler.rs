//! The profiler, from Qdrant's log of slow requests (`GET
//! /profiler/slow_requests`, manage access): every request of 50 ms or
//! more, from any client, grouped by content. Of each group Qdrant keeps
//! the slowest one, how many there were and when the first and the last
//! came; of each kind of request, the 32 slowest groups. A poll returns
//! the groups that got a new request since the last one, by the time of
//! that request. What takes less than 50 ms never shows: the profiler
//! says it's a sample.

use dbine_driver::{ProfiledStatement, ProfilerMode, ProfilerStarted};
use dbine_driver_elasticsearch::json::J;
use std::collections::HashMap;

/// What the profiler saw last: each group's newest request.
#[derive(Debug, Default)]
pub struct Watch {
    last: HashMap<String, String>,
}

/// The groups of the log (`result.requests`).
fn groups(log: &J) -> &[J] {
    log.get("requests").and_then(J::as_arr).unwrap_or_default()
}

/// A group's identity: its collection, kind and body.
fn key(g: &J) -> String {
    format!(
        "{}\u{1}{}\u{1}{}",
        g.get("collection_name").map(J::text).unwrap_or_default(),
        g.get("request_name").map(J::text).unwrap_or_default(),
        g.get("request_body").map(J::compact).unwrap_or_default()
    )
}

fn newest(g: &J) -> String {
    g.get("datetime_last")
        .or_else(|| g.get("datetime"))
        .map(J::text)
        .unwrap_or_default()
}

/// RFC 3339 → `YYYY-MM-DD HH:MM:SS.mmm` (UTC).
fn shown(t: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(t)
        .map(|d| {
            d.with_timezone(&chrono::Utc)
                .format("%Y-%m-%d %H:%M:%S%.3f")
                .to_string()
        })
        .unwrap_or_else(|_| t.to_string())
}

/// Starts watching: what the log has now is the past.
pub fn start(log: &J) -> (Watch, ProfilerStarted) {
    let mut w = Watch::default();
    for g in groups(log) {
        w.last.insert(key(g), newest(g));
    }
    let started = ProfilerStarted::new(ProfilerMode::Sampled, "GET /profiler/slow_requests")
        .note("Qdrant registra solo los pedidos de 50 ms o más: de cada grupo de pedidos iguales guarda el más lento y cuántos hubo, y de cada tipo de pedido, los 32 grupos más lentos desde que arrancó. Los pedidos más rápidos no aparecen, y con 32 grupos de un tipo, solo los que tardan más que el más rápido de ellos.");
    (w, started)
}

/// What's new in `log` since the last look, oldest first.
pub fn poll(watch: &mut Watch, log: &J) -> Vec<ProfiledStatement> {
    let mut fresh: Vec<(i64, ProfiledStatement)> = Vec::new();
    for g in groups(log) {
        let k = key(g);
        let last = newest(g);
        if watch.last.get(&k) == Some(&last) {
            continue;
        }
        watch.last.insert(k, last.clone());
        let duration_ms = crate::monitor::num(g.get("duration")).map(|s| s * 1000.0);
        let count = g.get("approx_count").and_then(J::as_u64).unwrap_or(1);
        let first = g.get("datetime_first").map(J::text).map(|t| shown(&t));
        let detail = match (count, first) {
            (n, Some(f)) if n > 1 => {
                format!("{n} pedidos iguales (aprox.) desde {f}; la duración es la del más lento")
            }
            _ => "1 pedido".to_string(),
        };
        let statement = ProfiledStatement {
            time: shown(&last),
            duration_ms,
            text: format!(
                "{} {}",
                g.get("request_name").map(J::text).unwrap_or_default(),
                g.get("request_body").map(J::compact).unwrap_or_default()
            ),
            database: g.get("collection_name").map(J::text),
            detail: Some(detail),
            cpu_ms: crate::monitor::num(g.get("cpu_usage_ratio"))
                .zip(duration_ms)
                .map(|(r, d)| r * d),
            ..Default::default()
        };
        let at = crate::monitor::millis(Some(&J::Str(last))).unwrap_or(0);
        fresh.push((at, statement));
    }
    fresh.sort_by_key(|(at, _)| *at);
    fresh.into_iter().map(|(_, s)| s).collect()
}

impl crate::QdrantSession {
    /// The slow-requests log, or why it can't be read.
    async fn slow_requests(&self) -> dbine_driver::Result<J> {
        let rb = self
            .client
            .get(format!("{}/profiler/slow_requests?limit=10000", self.base))
            .timeout(std::time::Duration::from_secs(20));
        let (status, body) = dbine_driver_elasticsearch::http::send(rb).await?;
        match status {
            200..=299 => {
                let j = J::parse(&body).map_err(|e| {
                    dbine_driver::Error::Query(format!("Respuesta inesperada del servidor: {e}"))
                })?;
                Ok(j.get("result").cloned().unwrap_or(j))
            }
            401 | 403 => Err(dbine_driver::Error::Query(
                "El profiler lee el registro de pedidos lentos, que pide la clave de administración (service.api_key) o un JWT con access «m».".into(),
            )),
            404 => Err(dbine_driver::Error::Unsupported(
                "Este servidor de Qdrant no tiene el registro de pedidos lentos (GET /profiler/slow_requests, de las versiones nuevas).".into(),
            )),
            _ => Err(dbine_driver::Error::Query(crate::error_text(status, &body))),
        }
    }

    pub(crate) async fn profiler_begin(&mut self) -> dbine_driver::Result<ProfilerStarted> {
        let log = self.slow_requests().await?;
        let (watch, started) = start(&log);
        self.profiler = Some(watch);
        Ok(started)
    }

    pub(crate) async fn profiler_next(&mut self) -> dbine_driver::Result<Vec<ProfiledStatement>> {
        let mut watch = self
            .profiler
            .take()
            .ok_or_else(|| dbine_driver::Error::State("el profiler no está iniciado".into()))?;
        let r = self.slow_requests().await.map(|log| poll(&mut watch, &log));
        self.profiler = Some(watch);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(entries: &str) -> J {
        J::parse(&format!(r#"{{"requests":[{entries}]}}"#)).unwrap()
    }

    const INDEX: &str = r#"{"collection_name":"demo","duration":0.355,"datetime":"2026-11-28T21:32:56.682021041Z","datetime_first":"2026-11-28T21:32:56.682021041Z","datetime_last":"2026-11-28T21:33:09.801944579Z","request_name":"points-update","approx_count":2,"cpu_usage_ratio":0.5,"request_body":{"create_index":{"field_name":"title","field_schema":"keyword"}}}"#;
    const SCROLL: &str = r#"{"collection_name":"demo","duration":0.1,"datetime":"2026-11-28T21:40:00Z","datetime_first":"2026-11-28T21:40:00Z","datetime_last":"2026-11-28T21:40:00Z","request_name":"scroll","approx_count":1,"request_body":{"limit":101}}"#;

    #[test]
    fn what_was_there_is_the_past() {
        let (mut w, started) = start(&log(INDEX));
        assert_eq!(started.mode, ProfilerMode::Sampled);
        assert_eq!(started.source, "GET /profiler/slow_requests");
        assert!(started.note.as_deref().unwrap().contains("50 ms"));
        assert!(poll(&mut w, &log(INDEX)).is_empty());
    }

    #[test]
    fn new_groups_and_new_requests_of_old_ones() {
        let (mut w, _) = start(&log(""));
        let seen = poll(&mut w, &log(&format!("{SCROLL},{INDEX}")));
        // Oldest first, by their newest request.
        assert_eq!(seen.len(), 2);
        let index = &seen[0];
        assert_eq!(index.time, "2026-11-28 21:33:09.801");
        assert_eq!(index.duration_ms, Some(355.0));
        assert_eq!(
            index.text,
            r#"points-update {"create_index":{"field_name":"title","field_schema":"keyword"}}"#
        );
        assert_eq!(index.database.as_deref(), Some("demo"));
        assert_eq!(index.cpu_ms, Some(177.5));
        assert!(
            index.detail.as_deref().unwrap().contains("2 pedidos"),
            "{:?}",
            index.detail
        );
        assert_eq!(seen[1].text, r#"scroll {"limit":101}"#);
        // Nothing new.
        assert!(poll(&mut w, &log(&format!("{SCROLL},{INDEX}"))).is_empty());
        // Another request of the same group: it shows again.
        let again = SCROLL.replace(
            r#""datetime_last":"2026-11-28T21:40:00Z""#,
            r#""datetime_last":"2026-11-28T21:41:00Z""#,
        );
        let seen = poll(&mut w, &log(&format!("{again},{INDEX}")));
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].time, "2026-11-28 21:41:00.000");
    }
}
