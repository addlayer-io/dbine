//! "Comparar configuración": what a HelixDB server tells of its setup.
//!
//! HelixDB is configured with environment variables at startup
//! (`HELIX_DATA_DIR`, `S3_BUCKET`, `HELIX_DISK_CACHE_BYTES`…) and its API
//! has no call that lists them, nor its version. What it does report:
//! `GET /healthz` its role on the storage (`mode`), and `GET
//! /v2/diagnostics` checks whose fixed summaries name the storage backend
//! and whether the disk cache warms at startup, and whose memory detail
//! gives the memory limit and the caches' budget. A Helix Cloud gateway
//! serves neither. Nothing here is changed by a statement: no script.

use dbine_driver::settings::{ServerSettings, Setting};
use dbine_driver_elasticsearch::json::J;

/// The diagnostics' check `id`: `(status, summary, detail)`.
fn check<'a>(diagnostics: Option<&'a J>, id: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let checks = diagnostics?.get("checks")?.as_arr()?;
    let c = checks
        .iter()
        .find(|c| c.get("id").and_then(J::as_str) == Some(id))?;
    let field = |k: &str| c.get(k).and_then(J::as_str).unwrap_or("");
    Some((field("status"), field("summary"), field("detail")))
}

/// The storage backend, from the summary of `storage.durability`.
fn storage(summary: &str) -> Option<&'static str> {
    Some(match summary {
        "Data is kept in memory only" => "memory",
        "Data is stored on local disk" => "disk",
        "Data is stored in S3" => "s3",
        "Data is stored in GCS" => "gcs",
        "Data is stored in Azure Blob Storage" => "azure",
        _ => return None,
    })
}

/// `HELIX_DISK_CACHE_WARM`, from the summary of `cache.warm`.
fn cache_warm(summary: &str) -> Option<&'static str> {
    match summary {
        "The disk cache warms at startup" => Some("on"),
        "The disk cache does not warm at startup" => Some("off"),
        _ => None,
    }
}

/// `(caches' budget, memory limit)` from the detail of `resources.memory`:
/// "Cache budgets total 960.0 MiB of the 1.0 GiB this process may use…".
fn memory(detail: &str) -> Option<(String, String)> {
    let rest = detail.split_once("Cache budgets total ")?.1;
    let (cache, rest) = rest.split_once(" of the ")?;
    let limit = rest.split_once(" this process may use")?.0;
    Some((cache.trim().to_string(), limit.trim().to_string()))
}

fn setting(category: &str, name: &str, value: &str, kind: &str, description: &str) -> Setting {
    let mut s = Setting::server(name, Some(value.to_string()));
    s.category = Some(category.into());
    s.kind = Some(kind.into());
    s.description = Some(description.into());
    s
}

/// The settings, from `/healthz` and `/v2/diagnostics` of a `local`
/// server (a Helix Cloud gateway serves neither) and whether the server
/// takes Cypher and SQL.
pub fn read(
    local: bool,
    health: Option<&J>,
    diagnostics: Option<&J>,
    cypher: bool,
) -> ServerSettings {
    let mut settings = Vec::new();
    let mut s = setting(
        "query",
        "cypher_sql",
        if cypher { "true" } else { "false" },
        "bool",
        "El servidor acepta Cypher y SQL (POST /v2/cypher, POST /v2/sql), que llegaron con la imagen v0.0.13.",
    );
    s.read_only = true;
    settings.push(s);
    if let Some(mode) = health.and_then(|h| h.get("mode")).map(J::text) {
        let mut s = setting(
            "storage",
            "mode",
            &mode,
            "enum",
            "El papel de este servidor sobre su almacenamiento: writer (escribe) o reader (solo lee el de un writer).",
        );
        s.restart = Some(true);
        s.source = Some("GET /healthz".into());
        settings.push(s);
    }
    if let Some(backend) = check(diagnostics, "storage.durability").and_then(|c| storage(c.1)) {
        let mut s = setting(
            "storage",
            "storage",
            backend,
            "enum",
            "Dónde guarda los datos: en memoria, o lo que fijan al arrancar HELIX_DATA_DIR (disco local), S3_BUCKET, GCS_BUCKET o AZURE_CONTAINER_NAME.",
        );
        s.default = Some("memory".into());
        s.restart = Some(true);
        s.source = Some("GET /v2/diagnostics".into());
        settings.push(s);
    }
    if let Some(warm) = check(diagnostics, "cache.warm").and_then(|c| cache_warm(c.1)) {
        let mut s = setting(
            "cache",
            "HELIX_DISK_CACHE_WARM",
            warm,
            "enum",
            "Si la caché de disco se llena al arrancar con las filas de búsqueda vectorial y los metadatos que están en el almacenamiento remoto.",
        );
        s.default = Some("on".into());
        s.restart = Some(true);
        s.source = Some("GET /v2/diagnostics".into());
        settings.push(s);
    }
    if let Some((cache, limit)) = check(diagnostics, "resources.memory").and_then(|c| memory(c.2)) {
        let mut s = setting(
            "resources",
            "memory_limit",
            &limit,
            "string",
            "La memoria que el proceso puede usar: el límite de su cgroup o, sin él, la memoria física.",
        );
        s.read_only = true;
        settings.push(s);
        let mut s = setting(
            "resources",
            "cache_budget",
            &cache,
            "string",
            "Lo que suman los presupuestos de las cachés (HELIX_DISK_CACHE_MEMORY_BYTES, HELIX_DISK_CACHE_BYTES y las de los índices).",
        );
        s.restart = Some(true);
        settings.push(s);
    }
    let mut notes = vec![
        "HelixDB se configura con variables de entorno al arrancar (HELIX_DATA_DIR, S3_BUCKET, HELIX_DISK_CACHE_BYTES, HELIX_WAL_FLUSH_INTERVAL_MS, HELIX_SST_COMPRESSION…) y su API no las lista: DBine muestra lo que el servidor informa de ellas en GET /healthz y GET /v2/diagnostics. Se cambian en el entorno del servidor y reiniciándolo, no con sentencias.".to_string(),
        "HelixDB no informa la versión de su imagen por la API: DBine muestra la de la API (v2).".to_string(),
    ];
    if !local {
        notes.push(crate::unsupported::CLOUD_DIAGNOSTICS.into());
    } else if health.is_none() || diagnostics.is_none() {
        notes.push(
            "El servidor no respondió GET /healthz o GET /v2/diagnostics como se esperaba: falta lo que informan.".into(),
        );
    }
    ServerSettings {
        version: "API v2".into(),
        edition: Some(if local { "HelixDB" } else { "Helix Cloud" }.into()),
        settings,
        extensions: Vec::new(),
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnostics(storage: &str, memory: &str) -> J {
        J::parse(&format!(
            r#"{{"uptime_secs":3,"checks":[
              {{"id":"storage.durability","category":"storage","summary":"{storage}","status":"warn","detail":"x"}},
              {{"id":"cache.warm","category":"cache","summary":"The disk cache does not warm at startup","status":"warn","detail":"x"}},
              {{"id":"resources.memory","category":"resources","summary":"s","status":"warn","detail":"{memory}"}}
            ]}}"#
        ))
        .unwrap()
    }

    #[test]
    fn local_server() {
        let health = J::parse(r#"{"mode":"writer","ready":true,"storage":"open"}"#).unwrap();
        let d = diagnostics(
            "Data is stored in S3",
            "Cache budgets total 960.0 MiB of the 1.0 GiB this process may use, leaving 64.0 MiB for queries.",
        );
        let got = read(true, Some(&health), Some(&d), true);
        assert_eq!(got.version, "API v2");
        assert_eq!(got.edition.as_deref(), Some("HelixDB"));
        let find = |n: &str| got.settings.iter().find(|s| s.name == n).unwrap();
        assert_eq!(find("mode").value.as_deref(), Some("writer"));
        let st = find("storage");
        assert_eq!(st.value.as_deref(), Some("s3"));
        assert_eq!(st.restart, Some(true));
        assert_eq!(find("HELIX_DISK_CACHE_WARM").value.as_deref(), Some("off"));
        assert_eq!(find("memory_limit").value.as_deref(), Some("1.0 GiB"));
        assert!(find("memory_limit").read_only);
        assert_eq!(find("cache_budget").value.as_deref(), Some("960.0 MiB"));
        assert_eq!(find("cypher_sql").value.as_deref(), Some("true"));
        assert_eq!(got.notes.len(), 2);
    }

    #[test]
    fn unknown_texts_and_cloud() {
        let d = diagnostics(
            "Something new",
            "Neither a cgroup limit nor the physical memory size is readable.",
        );
        let got = read(false, None, Some(&d), false);
        let names: Vec<_> = got.settings.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["cypher_sql", "HELIX_DISK_CACHE_WARM"]);
        assert_eq!(got.edition.as_deref(), Some("Helix Cloud"));
        assert!(got.notes.iter().any(|n| n.contains("Helix Cloud")));
        let cloud = read(false, None, None, true);
        assert_eq!(cloud.notes.len(), 3);
        let broken = read(true, None, None, true);
        assert_eq!(broken.edition.as_deref(), Some("HelixDB"));
        assert!(broken.notes.iter().any(|n| n.contains("no respondió")));
        assert_eq!(cloud.settings.len(), 1);
    }

    #[test]
    fn backends() {
        assert_eq!(storage("Data is kept in memory only"), Some("memory"));
        assert_eq!(storage("Data is stored on local disk"), Some("disk"));
        assert_eq!(storage("Data is stored in GCS"), Some("gcs"));
        assert_eq!(
            storage("Data is stored in Azure Blob Storage"),
            Some("azure")
        );
        assert_eq!(cache_warm("The disk cache warms at startup"), Some("on"));
        assert_eq!(memory("nothing"), None);
    }
}
