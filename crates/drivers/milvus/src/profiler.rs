//! The profiler, from Milvus's slow-query log (`/api/v1/_cluster/slow_query`
//! on the management port): every query and search of any client that
//! took longer than `proxy.slowQuerySpanInSeconds` (1 s by default), each
//! with its trace id. A poll returns the ones the profiler hasn't seen,
//! oldest first. What's faster never shows: the profiler says it's a
//! sample.

use dbine_driver::{ProfiledStatement, ProfilerMode, ProfilerStarted};
use dbine_driver_elasticsearch::json::J;
use std::collections::HashSet;

/// What the profiler saw: the trace ids.
#[derive(Debug, Default)]
pub struct Watch {
    seen: HashSet<String>,
}

fn entries(log: &J) -> &[J] {
    log.as_arr().unwrap_or_default()
}

/// An entry's identity: its trace id, else all of it.
fn key(e: &J) -> String {
    e.get("trace_id")
        .map(J::text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| e.compact())
}

/// `1.409481137s`, `850ms`, `2m3.5s` → milliseconds.
pub fn duration_ms(text: &str) -> Option<f64> {
    let t = text.trim();
    let mut total = 0.0;
    let mut rest = t;
    let mut any = false;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let n: f64 = rest[..end].parse().ok()?;
        rest = &rest[end..];
        let (factor, len) = if rest.starts_with("ms") {
            (1.0, 2)
        } else if rest.starts_with("µs") {
            (0.001, "µs".len())
        } else if rest.starts_with("us") {
            (0.001, 2)
        } else if rest.starts_with("ns") {
            (0.000_001, 2)
        } else if rest.starts_with('s') {
            (1000.0, 1)
        } else if rest.starts_with('m') {
            (60_000.0, 1)
        } else if rest.starts_with('h') {
            (3_600_000.0, 1)
        } else {
            return None;
        };
        total += n * factor;
        rest = &rest[len..];
        any = true;
    }
    any.then_some(total)
}

/// Starts watching: what the log has now is the past. `threshold`:
/// `proxy.slowQuerySpanInSeconds`, when known.
pub fn start(log: &J, threshold: Option<&str>) -> (Watch, ProfilerStarted) {
    let mut w = Watch::default();
    for e in entries(log) {
        w.seen.insert(key(e));
    }
    let span = threshold.unwrap_or("1");
    let started = ProfilerStarted::new(ProfilerMode::Sampled, "GET /api/v1/_cluster/slow_query")
        .note(format!("Milvus registra solo las consultas y búsquedas que tardan más de {span} s (proxy.slowQuerySpanInSeconds), de cualquier cliente: las más rápidas no aparecen. Las escrituras y la administración no se registran."));
    (w, started)
}

/// What's new in `log` since the last look, oldest first.
pub fn poll(watch: &mut Watch, log: &J) -> Vec<ProfiledStatement> {
    let mut fresh: Vec<ProfiledStatement> = Vec::new();
    for e in entries(log) {
        if !watch.seen.insert(key(e)) {
            continue;
        }
        let params = e.get("query_params");
        let what = e.get("type").map(J::text).unwrap_or_default();
        let collection = e.get("collection").map(J::text).unwrap_or_default();
        let text = match params {
            Some(p) => format!("{what} {collection} {}", p.compact()),
            None => format!("{what} {collection}"),
        };
        let mut detail = Vec::new();
        if let Some(c) = e
            .get("consistency_level")
            .map(J::text)
            .filter(|c| !c.is_empty())
        {
            detail.push(format!("Consistencia: {c}"));
        }
        if let Some(p) = e.get("partitions").map(J::text).filter(|p| !p.is_empty()) {
            detail.push(format!("Particiones: {p}"));
        }
        if let Some(t) = e.get("trace_id").map(J::text).filter(|t| !t.is_empty()) {
            detail.push(format!("Traza: {t}"));
        }
        fresh.push(ProfiledStatement {
            time: e.get("time").map(J::text).unwrap_or_default(),
            duration_ms: e
                .get("duration")
                .and_then(J::as_str)
                .and_then(duration_ms)
                .map(|d| (d * 1000.0).round() / 1000.0),
            text,
            database: e.get("database").map(J::text).filter(|d| !d.is_empty()),
            user: e.get("user").map(J::text).filter(|u| !u.is_empty()),
            // One label and its value per line, each translated as is.
            detail: (!detail.is_empty()).then(|| detail.join("\n")),
            ..Default::default()
        });
    }
    fresh.sort_by(|a, b| a.time.cmp(&b.time));
    fresh
}

impl crate::MilvusSession {
    async fn slow_queries(&self) -> dbine_driver::Result<J> {
        match self.admin_json("_cluster/slow_query").await? {
            J::Null => Ok(J::Arr(Vec::new())),
            j => Ok(j),
        }
    }

    pub(crate) async fn profiler_begin(&mut self) -> dbine_driver::Result<ProfilerStarted> {
        let log = self.slow_queries().await?;
        let threshold = self
            .admin_json("_cluster/configs")
            .await
            .ok()
            .and_then(|c| c.get("proxy.slowqueryspaninseconds").map(J::text))
            .map(|v| v.split('[').next().unwrap_or_default().trim().to_string())
            .filter(|v| !v.is_empty());
        let (watch, started) = start(&log, threshold.as_deref());
        self.profiler = Some(watch);
        Ok(started)
    }

    pub(crate) async fn profiler_next(&mut self) -> dbine_driver::Result<Vec<ProfiledStatement>> {
        let mut watch = self
            .profiler
            .take()
            .ok_or_else(|| dbine_driver::Error::State("el profiler no está iniciado".into()))?;
        let r = self.slow_queries().await.map(|log| poll(&mut watch, &log));
        self.profiler = Some(watch);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERY: &str = r#"{"time":"2026-11-29 06:59:09","role":"proxy","database":"default","collection":"docs","consistency_level":"Bounded","use_default_consistency":true,"duration":"1.409481137s","query_params":{"expr":"id >= 0","output_fields":"*"},"type":"Query","trace_id":"59bf"}"#;
    const SEARCH: &str = r#"{"time":"2026-11-29 06:58:00","role":"proxy","database":"ventas","collection":"docs","partitions":"p1","duration":"2m3.5s","user":"ana","query_params":{"search_params":[{"nq":[1]}]},"type":"Search","trace_id":"77aa"}"#;

    fn log(e: &str) -> J {
        J::parse(&format!("[{e}]")).unwrap()
    }

    #[test]
    fn durations() {
        assert_eq!(duration_ms("1.5s"), Some(1500.0));
        assert_eq!(duration_ms("850ms"), Some(850.0));
        assert_eq!(duration_ms("2m3.5s"), Some(123_500.0));
        assert_eq!(duration_ms("12µs"), Some(0.012));
        assert_eq!(duration_ms("x"), None);
        assert_eq!(duration_ms(""), None);
    }

    #[test]
    fn what_was_there_is_the_past_and_the_new_comes_oldest_first() {
        let (mut w, started) = start(&log(QUERY), Some("1"));
        assert_eq!(started.mode, ProfilerMode::Sampled);
        assert!(started.note.as_deref().unwrap().contains("más de 1 s"));
        assert!(poll(&mut w, &log(QUERY)).is_empty());
        let seen = poll(&mut w, &log(&format!("{QUERY},{SEARCH}")));
        assert_eq!(seen.len(), 1);
        let s = &seen[0];
        assert_eq!(s.time, "2026-11-29 06:58:00");
        assert_eq!(s.duration_ms, Some(123_500.0));
        assert_eq!(s.text, r#"Search docs {"search_params":[{"nq":[1]}]}"#);
        assert_eq!(s.database.as_deref(), Some("ventas"));
        assert_eq!(s.user.as_deref(), Some("ana"));
        assert_eq!(s.detail.as_deref(), Some("Particiones: p1\nTraza: 77aa"));
        let (mut w, _) = start(&J::Null, None);
        let both = poll(&mut w, &log(&format!("{QUERY},{SEARCH}")));
        assert_eq!(both[0].time, "2026-11-29 06:58:00");
        assert_eq!(both[1].duration_ms, Some(1409.481));
    }
}
