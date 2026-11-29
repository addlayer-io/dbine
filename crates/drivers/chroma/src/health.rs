//! "Chequeo de salud" findings of a Chroma database
//! ([`dbine_driver::Session::health_checks`]), each with the console
//! requests that fix it where there's a fix:
//!
//! - the server's own healthcheck: its executor (reads and searches) and
//!   its log client (writes) ready;
//! - no API key, or one sent over plain HTTP;
//! - per collection: emptied (records deleted, size kept), never written
//!   (no embedding yet, so no size), metadata keys whose inverted index is
//!   off (a `where` on them fails) and the document's full-text index off
//!   (a `where_document` fails);
//! - on Chroma Cloud: writes its indexes haven't taken in yet
//!   (`indexing_status`), and collections near the 256 forks a fork tree
//!   allows (`fork_count`).

use crate::server::{CloudReads, Listed};
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver_elasticsearch::json::J;

const CONFIG: &str = "Configuración";
const PERFORMANCE: &str = "Rendimiento";
const SECURITY: &str = "Seguridad";
const SPACE: &str = "Espacio";

/// Collections whose records are counted, at most.
pub const MAX_COLLECTIONS: usize = 200;
/// Collections Chroma Cloud is asked about, at most.
pub const MAX_CLOUD: usize = 50;
/// Unindexed writes from which the lag is a warning.
pub const BIG_LAG: u64 = 10_000;
/// Forks from which a collection is near Chroma Cloud's 256 per tree.
pub const NEAR_FORK_LIMIT: u64 = 200;

/// What the checks look at.
pub struct Facts<'a> {
    /// `GET /api/v2/healthcheck`, or why it couldn't be read.
    pub health: Result<&'a J, String>,
    /// The database's collections, the first [`MAX_COLLECTIONS`] counted.
    pub collections: &'a [Listed],
    pub cloud: &'a CloudReads,
    /// The connection sends an API key.
    pub has_key: bool,
    /// The server's URL.
    pub base: &'a str,
    /// Collections in the database (`collections` may hold fewer).
    pub total_collections: usize,
}

/// The findings.
pub fn checks(f: &Facts) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    server(&mut out, &f.health);
    key(&mut out, f.has_key, f.base);
    collections(&mut out, f.collections);
    cloud(&mut out, f.cloud);
    if f.total_collections > f.collections.len() {
        out.push(
            HealthCheck::new(
                "collections_partial",
                CONFIG,
                format!(
                    "Se revisaron {} de {} colecciones",
                    f.collections.len(),
                    f.total_collections
                ),
                Severity::Info,
            )
            .detail("Los chequeos por colección miran las primeras en orden alfabético; las demás no se revisaron."),
        );
    }
    out
}

fn server(out: &mut Vec<HealthCheck>, health: &Result<&J, String>) {
    let h = match health {
        Ok(h) => *h,
        Err(e) => {
            out.push(
                HealthCheck::new(
                    "server",
                    CONFIG,
                    "No se pudo leer el healthcheck del servidor",
                    Severity::Warning,
                )
                .detail(format!(
                    "Chroma no contestó GET /api/v2/healthcheck, que dice si el servidor puede atender lecturas y escrituras: {e}"
                )),
            );
            return;
        }
    };
    let is = |k: &str| h.get(k).and_then(J::as_bool);
    let (executor, log) = (is("is_executor_ready"), is("is_log_client_ready"));
    if executor != Some(false) && log != Some(false) {
        out.push(
            HealthCheck::new("server", CONFIG, "El servidor de Chroma está listo", Severity::Ok)
                .detail("Su ejecutor atiende las lecturas y búsquedas, y su registro de escrituras las recibe (GET /api/v2/healthcheck)."),
        );
        return;
    }
    let mut detail = Vec::new();
    if executor == Some(false) {
        detail
            .push("El ejecutor no está listo: las lecturas y búsquedas fallan hasta que arranque.");
    }
    if log == Some(false) {
        detail.push(
            "El registro de escrituras no está listo: las escrituras fallan hasta que arranque.",
        );
    }
    detail.push("Suele pasar mientras el servidor arranca; si sigue así, mirá su log.");
    out.push(
        HealthCheck::new(
            "server",
            CONFIG,
            "El servidor de Chroma no está listo",
            Severity::Critical,
        )
        .detail(detail.join(" ")),
    );
}

fn key(out: &mut Vec<HealthCheck>, has_key: bool, base: &str) {
    let host = base
        .split("://")
        .nth(1)
        .unwrap_or(base)
        .split(['/', ':'])
        .next()
        .unwrap_or_default();
    let loopback = matches!(host, "localhost" | "[") || host.starts_with("127.");
    let plain = base.starts_with("http://");
    out.push(match (has_key, plain && !loopback) {
        (false, _) => HealthCheck::new(
            "api_key",
            SECURITY,
            "La conexión no usa clave de API",
            Severity::Warning,
        )
        .detail("El servidor propio de Chroma no pide credenciales: cualquiera que llegue a su puerto lee, cambia o borra colecciones. Dejalo solo en una red privada, o ponele delante un proxy que pida un token (y TLS); Chroma Cloud pide su clave siempre."),
        (true, true) => HealthCheck::new(
            "api_key",
            SECURITY,
            "La clave de API viaja sin cifrar (HTTP)",
            Severity::Warning,
        )
        .detail("La conexión usa http: la clave va en texto plano y cualquiera en la red puede copiarla. Usá https (TLS) hacia el servidor o el proxy que la pide."),
        (true, false) => {
            HealthCheck::new("api_key", SECURITY, "La conexión usa clave de API", Severity::Ok)
        }
    });
}

/// DBine's `DELETE` of each collection, a request per collection (see
/// [`crate::drop_guard`]: a record written since the count goes first if it
/// holds a list).
fn drops(names: &[String]) -> String {
    names
        .iter()
        .map(|n| crate::drop_guard::request(n))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Whether an index of the schema's `keys.<key>` is off.
fn index_off(value_types: &J, suffix: &str) -> bool {
    value_types.as_obj().into_iter().flatten().any(|(_, idx)| {
        idx.as_obj().into_iter().flatten().any(|(name, v)| {
            name.ends_with(suffix) && v.get("enabled").and_then(J::as_bool) == Some(false)
        })
    })
}

fn collections(out: &mut Vec<HealthCheck>, list: &[Listed]) {
    let emptied: Vec<String> = list
        .iter()
        .filter(|c| c.count == Some(0) && c.dimension().is_some())
        .map(|c| c.name.clone())
        .collect();
    if !emptied.is_empty() {
        out.push(
            HealthCheck::new(
                "collections_empty",
                SPACE,
                format!("{} colecciones vacías", emptied.len()),
                Severity::Info,
            )
            .detail("Tuvieron registros y ya no tienen ninguno; conservan el tamaño de sus embeddings, sus índices y su configuración. Si nadie las usa, se pueden borrar: revisá el script antes de correrlo.")
            .fix(drops(&emptied))
            .objects(emptied),
        );
    }
    let unwritten: Vec<String> = list
        .iter()
        .filter(|c| c.dimension().is_none())
        .map(|c| c.name.clone())
        .collect();
    if !unwritten.is_empty() {
        out.push(
            HealthCheck::new(
                "collections_unwritten",
                CONFIG,
                format!("{} colecciones sin ningún embedding todavía", unwritten.len()),
                Severity::Info,
            )
            .detail("Chroma fija el tamaño de los embeddings de una colección con el primero que se escribe: hasta entonces acepta cualquiera, y el primero que llegue manda.")
            .objects(unwritten),
        );
    }
    let mut keys = Vec::new();
    let mut no_fts = Vec::new();
    for c in list {
        for (k, vts) in c
            .info
            .at(&["schema", "keys"])
            .and_then(J::as_obj)
            .into_iter()
            .flatten()
        {
            if k == "#document" {
                if index_off(vts, "fts_index") {
                    no_fts.push(c.name.clone());
                }
            } else if !k.starts_with('#') && index_off(vts, "_inverted_index") {
                keys.push(format!("{}.{k}", c.name));
            }
        }
    }
    if !keys.is_empty() {
        out.push(
            HealthCheck::new(
                "keys_not_indexed",
                PERFORMANCE,
                format!("{} claves de los metadatos sin índice: no se puede filtrar por ellas", keys.len()),
                Severity::Info,
            )
            .detail("Chroma contesta con un error a un where sobre una clave con el índice invertido apagado («indexing is disabled»). Apagarlo hace más rápidas las escrituras, y suele ser a propósito. El índice no se vuelve a encender en la misma colección: para filtrar por esas claves, creá una colección con el índice encendido y copiá los registros (Clonar tabla).")
            .objects(keys),
        );
    }
    if !no_fts.is_empty() {
        out.push(
            HealthCheck::new(
                "document_fts_off",
                PERFORMANCE,
                format!("{} colecciones sin búsqueda de texto en el documento", no_fts.len()),
                Severity::Info,
            )
            .detail("El índice de texto completo del documento está apagado: un where_document ($contains, $regex) sobre esas colecciones falla. No se vuelve a encender en la misma colección: hace falta una colección nueva con el índice y copiar los registros (Clonar tabla).")
            .objects(no_fts),
        );
    }
}

fn cloud(out: &mut Vec<HealthCheck>, c: &CloudReads) {
    let mut lagging = Vec::new();
    let mut worst = 0;
    for (name, st) in &c.indexing {
        let n = st.get("num_unindexed_ops").and_then(J::as_u64).unwrap_or(0);
        if n == 0 {
            continue;
        }
        worst = worst.max(n);
        let total = st.get("total_ops").map(J::text).unwrap_or_default();
        lagging.push(format!("{name} ({n} de {total} sin indexar)"));
    }
    if !lagging.is_empty() {
        out.push(
            HealthCheck::new(
                "indexing_lag",
                PERFORMANCE,
                format!("{} colecciones con escrituras sin indexar", lagging.len()),
                if worst >= BIG_LAG {
                    Severity::Warning
                } else {
                    Severity::Info
                },
            )
            .detail("Chroma Cloud indexa en segundo plano: hasta que una escritura entra al índice, las búsquedas la recorren sin índice, más lento. Suele ponerse al día sola; si no baja, la colección recibe más escrituras de las que se indexan.")
            .objects(lagging),
        );
    }
    let near: Vec<String> = c
        .forks
        .iter()
        .filter(|(_, n)| *n >= NEAR_FORK_LIMIT)
        .map(|(name, n)| format!("{name} ({n} forks)"))
        .collect();
    if !near.is_empty() {
        out.push(
            HealthCheck::new(
                "forks_near_limit",
                CONFIG,
                format!("{} colecciones cerca del límite de forks de Chroma Cloud", near.len()),
                Severity::Warning,
            )
            .detail("Chroma Cloud permite 256 forks por árbol, y cuentan también los de colecciones borradas; pasado el límite, un fork nuevo falla con NUM_FORKS. Para empezar un árbol nuevo, copiá la colección entera (Clonar tabla).")
            .objects(near),
        );
    }
}

impl crate::ChromaSession {
    /// Reads what the checks look at: the healthcheck, `database`'s
    /// collections (the first [`MAX_COLLECTIONS`] counted) and, on Chroma
    /// Cloud, the indexing and forks of the first [`MAX_CLOUD`].
    pub(crate) async fn health(&self, database: &str) -> dbine_driver::Result<Vec<HealthCheck>> {
        let health = match self
            .raw_get(&format!("{}/healthcheck", crate::paths::API))
            .await
        {
            Ok((_, j @ J::Obj(_))) => Ok(j),
            Ok((status, other)) => Err(crate::error_text(status, &other.text())),
            Err(e) => Err(e.to_string()),
        };
        let total = self.collections_count(database).await.ok();
        let mut list = self.listed(database).await?;
        self.count_some(database, &mut list, MAX_COLLECTIONS).await;
        let total = total
            .map(|n| n as usize)
            .unwrap_or(list.len())
            .max(list.len());
        list.truncate(MAX_COLLECTIONS);
        let cloud = self.cloud_reads(database, &list, MAX_CLOUD, true).await;
        Ok(checks(&Facts {
            health: health.as_ref().map_err(String::clone),
            collections: &list,
            cloud: &cloud,
            has_key: self.has_key,
            base: &self.base,
            total_collections: total,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn listed(name: &str, info: &str, count: Option<u64>) -> Listed {
        Listed {
            name: name.into(),
            info: j(info),
            count,
        }
    }

    fn find<'a>(c: &'a [HealthCheck], id: &str) -> Option<&'a HealthCheck> {
        c.iter().find(|x| x.id == id)
    }

    const OFF: &str = r##"{"id":"3","name":"notes","dimension":2,"schema":{"defaults":{},"keys":{
        "t":{"string":{"string_inverted_index":{"enabled":false,"config":{}}}},
        "n":{"int":{"int_inverted_index":{"enabled":true,"config":{}}}},
        "#document":{"string":{"fts_index":{"enabled":false,"config":{}}}}}}}"##;

    fn base_facts<'a>(list: &'a [Listed], cloud: &'a CloudReads, health: &'a J) -> Facts<'a> {
        Facts {
            health: Ok(health),
            collections: list,
            cloud,
            has_key: false,
            base: "http://127.0.0.1:8000",
            total_collections: list.len(),
        }
    }

    #[test]
    fn the_server_the_key_and_each_collection() {
        let list = [
            listed("docs", r#"{"id":"1","name":"docs","dimension":3}"#, Some(5)),
            listed(
                "emptied",
                r#"{"id":"2","name":"emptied","dimension":3}"#,
                Some(0),
            ),
            listed(
                "fresh",
                r#"{"id":"4","name":"fresh","dimension":null}"#,
                Some(0),
            ),
            listed("notes", OFF, Some(2)),
        ];
        let cloud = CloudReads {
            local: true,
            ..Default::default()
        };
        let ready = j(r#"{"is_executor_ready":true,"is_log_client_ready":true}"#);
        let c = checks(&base_facts(&list, &cloud, &ready));
        assert_eq!(find(&c, "server").unwrap().severity, Severity::Ok);
        // Chroma's own server checks no key.
        let key = find(&c, "api_key").unwrap();
        assert_eq!(key.severity, Severity::Warning);
        let emptied = find(&c, "collections_empty").unwrap();
        assert_eq!(emptied.objects, ["emptied"]);
        assert_eq!(emptied.severity, Severity::Info);
        assert_eq!(
            emptied.fix.as_deref(),
            Some("DELETE /collections/emptied?dbine_records_first=true")
        );
        let fresh = find(&c, "collections_unwritten").unwrap();
        assert_eq!(fresh.objects, ["fresh"]);
        assert!(fresh.fix.is_none());
        let keys = find(&c, "keys_not_indexed").unwrap();
        assert_eq!(keys.objects, ["notes.t"]);
        assert!(keys.fix.is_none());
        assert_eq!(find(&c, "document_fts_off").unwrap().objects, ["notes"]);
        // Nothing on Chroma Cloud's side from Chroma's own server.
        assert!(find(&c, "indexing_lag").is_none());
        assert!(find(&c, "forks_near_limit").is_none());
        assert!(find(&c, "collections_partial").is_none());
    }

    #[test]
    fn a_server_not_ready_and_a_key_in_clear() {
        let not = j(r#"{"is_executor_ready":true,"is_log_client_ready":false}"#);
        let cloud = CloudReads::default();
        let mut f = base_facts(&[], &cloud, &not);
        f.has_key = true;
        f.base = "http://chroma.example.com:8000";
        let c = checks(&f);
        let s = find(&c, "server").unwrap();
        assert_eq!(s.severity, Severity::Critical);
        assert!(s.detail.contains("escrituras"), "{}", s.detail);
        assert_eq!(find(&c, "api_key").unwrap().severity, Severity::Warning);
        // Over TLS, or to this machine: fine.
        f.base = "https://api.trychroma.com";
        assert_eq!(find(&checks(&f), "api_key").unwrap().severity, Severity::Ok);
        f.base = "http://localhost:8000";
        assert_eq!(find(&checks(&f), "api_key").unwrap().severity, Severity::Ok);
        // A healthcheck that couldn't be read.
        f.health = Err("boom (HTTP 500)".into());
        let s = checks(&f);
        let s = find(&s, "server").unwrap();
        assert_eq!(s.severity, Severity::Warning);
        assert!(s.detail.contains("boom"));
    }

    #[test]
    fn chroma_cloud_lag_and_forks() {
        let list = [
            listed("a", r#"{"id":"1","name":"a","dimension":3}"#, Some(5)),
            listed("b", r#"{"id":"2","name":"b","dimension":3}"#, Some(5)),
        ];
        let cloud = CloudReads {
            indexing: vec![
                (
                    "a".into(),
                    j(r#"{"num_unindexed_ops":20000,"total_ops":30000}"#),
                ),
                ("b".into(), j(r#"{"num_unindexed_ops":0,"total_ops":9}"#)),
            ],
            forks: vec![("a".into(), 3), ("b".into(), 230)],
            local: false,
        };
        let ready = j(r#"{"is_executor_ready":true,"is_log_client_ready":true}"#);
        let mut f = base_facts(&list, &cloud, &ready);
        f.total_collections = 300;
        let c = checks(&f);
        let lag = find(&c, "indexing_lag").unwrap();
        assert_eq!(lag.severity, Severity::Warning);
        assert_eq!(lag.objects, ["a (20000 de 30000 sin indexar)"]);
        let forks = find(&c, "forks_near_limit").unwrap();
        assert_eq!(forks.objects, ["b (230 forks)"]);
        assert!(find(&c, "collections_partial").is_some());
    }
}
