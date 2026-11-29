//! The reads the server's side shares (the monitor, the health checks, the
//! properties, index usage, permissions): a database's collections and
//! their counts, the server's own reports, and what only Chroma Cloud
//! answers (`indexing_status`, `fork_count`).

use crate::{local_only, paths, ChromaSession};
use dbine_driver::Result;
use dbine_driver_elasticsearch::http;
use dbine_driver_elasticsearch::json::J;
use std::time::{Duration, Instant};

/// Now, UTC, as `yyyymmdd_hhmmss`: a name's suffix.
pub fn utc_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    stamp_of(secs)
}

/// Seconds since the epoch as `yyyymmdd_hhmmss` (UTC).
pub fn stamp_of(secs: u64) -> String {
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}_{:02}{:02}{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// A collection as these reads see it: its info and, when read, its count.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub name: String,
    /// The collection's info, as the listing gives it.
    pub info: J,
    pub count: Option<u64>,
}

impl Listed {
    pub fn id(&self) -> &str {
        self.info.get("id").and_then(J::as_str).unwrap_or_default()
    }

    /// The embeddings' size; `None` until one is written.
    pub fn dimension(&self) -> Option<u32> {
        crate::collection::dimension(&self.info)
    }
}

/// What Chroma Cloud answers about some collections, by name; `local`:
/// the server said it doesn't implement them (Chroma's own server).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CloudReads {
    pub indexing: Vec<(String, J)>,
    pub forks: Vec<(String, u64)>,
    pub local: bool,
}

impl ChromaSession {
    /// A `GET` of an API path with its status, whatever it is (the
    /// healthcheck answers 503 with its findings).
    pub(crate) async fn raw_get(&self, path: &str) -> Result<(u16, J)> {
        let rb = self
            .client
            .get(format!("{}{path}", self.base))
            .timeout(Duration::from_secs(20));
        let (status, text) = http::send(rb).await?;
        Ok((status, J::parse(&text).unwrap_or(J::Str(text))))
    }

    /// The heartbeat's round trip, in milliseconds.
    pub(crate) async fn heartbeat_ms(&self) -> Result<f64> {
        let start = Instant::now();
        self.call("GET", &format!("{}/heartbeat", paths::API), None)
            .await?;
        Ok(start.elapsed().as_secs_f64() * 1000.0)
    }

    /// A database's collections path.
    pub(crate) fn collections_in(&self, database: &str) -> String {
        paths::collections(&self.tenant, database)
    }

    /// `database`'s collections, sorted by name.
    pub(crate) async fn listed(&self, database: &str) -> Result<Vec<Listed>> {
        let mut out: Vec<Listed> = self
            .list_all(&self.collections_in(database))
            .await?
            .into_iter()
            .filter_map(|info| {
                Some(Listed {
                    name: info.get("name")?.as_str()?.to_string(),
                    info,
                    count: None,
                })
            })
            .collect();
        out.sort_by_key(|c| c.name.to_lowercase());
        Ok(out)
    }

    /// The count of the first `max` of `list`; a collection dropped
    /// meanwhile keeps none.
    pub(crate) async fn count_some(&self, database: &str, list: &mut [Listed], max: usize) {
        let collections = self.collections_in(database);
        for c in list.iter_mut().take(max) {
            let path = format!("{collections}/{}/count", c.id());
            c.count = self
                .call("GET", &path, None)
                .await
                .ok()
                .and_then(|n| n.as_u64());
        }
    }

    /// `database`'s collections, as Chroma counts them.
    pub(crate) async fn collections_count(&self, database: &str) -> Result<u64> {
        let path = format!(
            "{}/collections_count",
            paths::database_path(&self.tenant, database)
        );
        Ok(self.call("GET", &path, None).await?.as_u64().unwrap_or(0))
    }

    /// `indexing_status` (and, with `forks`, `fork_count`) of the first
    /// `max` of `list` (Chroma Cloud). The first answer that says the
    /// server doesn't implement them ends the reads: none would answer.
    pub(crate) async fn cloud_reads(
        &self,
        database: &str,
        list: &[Listed],
        max: usize,
        forks: bool,
    ) -> CloudReads {
        let collections = self.collections_in(database);
        let mut out = CloudReads::default();
        for c in list.iter().take(max) {
            let base = format!("{collections}/{}", c.id());
            match self
                .call("GET", &format!("{base}/indexing_status"), None)
                .await
            {
                Ok(status) => out.indexing.push((c.name.clone(), status)),
                Err(e) if local_only(&e) => {
                    out.local = true;
                    break;
                }
                Err(_) => {}
            }
            if !forks {
                continue;
            }
            match self.call("GET", &format!("{base}/fork_count"), None).await {
                Ok(n) => {
                    if let Some(n) = n.get("count").and_then(J::as_u64) {
                        out.forks.push((c.name.clone(), n));
                    }
                }
                Err(e) if local_only(&e) => {
                    out.local = true;
                    break;
                }
                Err(_) => {}
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stamps() {
        assert_eq!(super::stamp_of(0), "19700101_000000");
        // 2026-11-29 10:15:00 UTC.
        assert_eq!(super::stamp_of(1_795_947_300), "20261129_101500");
        // A leap day.
        assert_eq!(super::stamp_of(951_782_400), "20000229_000000");
    }
}
