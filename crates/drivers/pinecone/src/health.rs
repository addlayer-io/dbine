//! "Chequeo de salud" findings of a Pinecone project
//! ([`dbine_driver::Session::health_checks`]), from each index's
//! description and stats, each with the console request that fixes it
//! where there's one:
//!
//! - indexes that failed to start, are disabled, or are still starting or
//!   scaling;
//! - deletion protection off;
//! - pod indexes nearly full (the fix is the next pod size), and dedicated
//!   read nodes nearly full or in error;
//! - serverless indexes with records and no backup nor backup schedule
//!   (when the project lists its backups);
//! - pod indexes, which Pinecone keeps for older projects;
//! - empty indexes;
//! - the API key sent over plain HTTP to a host that isn't this machine.

use crate::index::{seg, Deployment, IndexInfo};
use crate::monitor::num;
use crate::PineconeSession;
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver_elasticsearch::json::J;
use std::sync::Arc;

/// What the checks look at.
pub struct Facts<'a> {
    pub indexes: &'a [Arc<IndexInfo>],
    /// `(index, its describe_index_stats)`.
    pub stats: &'a [(String, J)],
    /// The indexes with a backup or a schedule; `None` when the project's
    /// backups couldn't be read.
    pub backed_up: Option<&'a [String]>,
    /// The control plane's URL.
    pub control: &'a str,
    /// The connection speaks API 2026-07: a vector index can be converted.
    pub documents_api: bool,
}

const STATE: &str = "Estado";
const SPACE: &str = "Espacio";
const BACKUPS: &str = "Backups";
const SECURITY: &str = "Seguridad";
const CONFIG: &str = "Configuración";

/// A pod index this full is worth a warning, and this full, critical.
const FULL_WARNING: f64 = 0.7;
const FULL_CRITICAL: f64 = 0.9;
/// Dedicated read nodes this full are worth a warning.
const READ_NODES_FULL: f64 = 0.8;

/// The next size of a pod type (`p1.x1` → `p1.x2`), when there is one.
pub fn next_pod_size(pod_type: &str) -> Option<String> {
    let (family, size) = pod_type.split_once(".x")?;
    let next = match size {
        "1" => "2",
        "2" => "4",
        "4" => "8",
        _ => return None,
    };
    Some(format!("{family}.x{next}"))
}

fn patch(index: &str, body: J) -> String {
    format!("PATCH /indexes/{}\n{}", seg(index), body.pretty())
}

fn obj(pairs: Vec<(&str, J)>) -> J {
    J::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

pub fn checks(f: &Facts) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    let stats_of = |name: &str| f.stats.iter().find(|(n, _)| n == name).map(|(_, j)| j);
    let mut indexes: Vec<&Arc<IndexInfo>> = f.indexes.iter().collect();
    indexes.sort_by_key(|i| i.name.to_lowercase());
    let records = |i: &IndexInfo| {
        stats_of(&i.name)
            .and_then(|j| j.get("totalVectorCount"))
            .and_then(J::as_u64)
    };

    // Each index's state.
    let with = |states: &[&str]| -> Vec<String> {
        indexes
            .iter()
            .filter(|i| states.contains(&i.state.as_str()))
            .map(|i| i.name.clone())
            .collect()
    };
    let failed = with(&["InitializationFailed", "Failed"]);
    let disabled = with(&["Disabled"]);
    let changing = with(&[
        "Initializing",
        "ScalingUp",
        "ScalingDown",
        "ScalingUpPodSize",
        "ScalingDownPodSize",
        "Terminating",
    ]);
    if !failed.is_empty() {
        out.push(
            HealthCheck::new("index_state", STATE, "Índices que no se pudieron crear", Severity::Critical)
                .detail("Pinecone no terminó de crear estos índices: no guardan ni devuelven registros. Hay que borrarlos y crearlos de nuevo; el motivo está en la consola de Pinecone.")
                .objects(failed),
        );
    }
    if !disabled.is_empty() {
        out.push(
            HealthCheck::new("index_state", STATE, "Índices deshabilitados", Severity::Warning)
                .detail("Pinecone deshabilitó estos índices (por ejemplo, por el plan del proyecto o por falta de pago): no atienden pedidos hasta que se habiliten.")
                .objects(disabled),
        );
    }
    if !changing.is_empty() {
        out.push(
            HealthCheck::new(
                "index_state",
                STATE,
                "Índices que se están creando, cambiando o borrando",
                Severity::Info,
            )
            .detail("Mientras no estén listos, Pinecone no atiende sus registros; terminan solos.")
            .objects(changing),
        );
    }
    if indexes.iter().all(|i| i.ready) {
        out.push(HealthCheck::new(
            "index_state",
            STATE,
            "Todos los índices están listos",
            Severity::Ok,
        ));
    }

    // Deletion protection.
    let unprotected: Vec<&&Arc<IndexInfo>> = indexes
        .iter()
        .filter(|i| i.raw.get("deletion_protection").and_then(J::as_str) != Some("enabled"))
        .collect();
    if unprotected.is_empty() {
        out.push(HealthCheck::new(
            "deletion_protection",
            SECURITY,
            "Todos los índices tienen protección contra borrado",
            Severity::Ok,
        ));
    } else {
        out.push(
            HealthCheck::new("deletion_protection", SECURITY, "Índices sin protección contra borrado", Severity::Info)
                .detail("Sin la protección, un DELETE /indexes/<índice> borra el índice y todos sus registros sin preguntar. Con ella, Pinecone se niega a borrarlo hasta que se desactive.")
                .objects(unprotected.iter().map(|i| i.name.clone()).collect())
                .fix(
                    unprotected
                        .iter()
                        .map(|i| patch(&i.name, obj(vec![("deletion_protection", J::Str("enabled".into()))])))
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                ),
        );
    }

    // How full pod indexes are.
    for i in indexes.iter().filter(|i| i.deployment == Deployment::Pod) {
        let Some(full) = stats_of(&i.name).and_then(|j| num(j, "indexFullness")) else {
            continue;
        };
        if full < FULL_WARNING {
            continue;
        }
        let pct = (full * 100.0).round();
        let mut h = HealthCheck::new(
            "pod_fullness",
            SPACE,
            format!("El índice «{}» usa el {pct} % de sus pods", i.name),
            if full >= FULL_CRITICAL {
                Severity::Critical
            } else {
                Severity::Warning
            },
        )
        .objects(vec![i.name.clone()]);
        let pod_type = i
            .spec()
            .and_then(|s| s.get("pod_type"))
            .and_then(J::as_str)
            .unwrap_or_default();
        match next_pod_size(pod_type) {
            Some(next) => {
                h = h
                    .detail(format!("Cuando se llena, Pinecone rechaza las escrituras. El tipo de pod siguiente ({next}) duplica la capacidad sin parar el índice."))
                    .fix(patch(
                        &i.name,
                        obj(vec![("spec", obj(vec![("pod", obj(vec![("pod_type", J::Str(next))]))]))]),
                    ));
            }
            None => {
                h = h.detail("Cuando se llena, Pinecone rechaza las escrituras. Sus pods ya son del tamaño mayor (x8): hace falta otro índice con más pods, creado desde una colección de este.");
            }
        }
        out.push(h);
    }

    // Dedicated read nodes.
    for i in &indexes {
        let Some(rc) = i.spec().and_then(|s| s.get("read_capacity")) else {
            continue;
        };
        match rc.at(&["status", "state"]).and_then(J::as_str) {
            Some("Error") => out.push(
                HealthCheck::new(
                    "read_capacity",
                    CONFIG,
                    format!(
                        "La capacidad de lectura del índice «{}» tiene un error",
                        i.name
                    ),
                    Severity::Critical,
                )
                .detail(
                    rc.at(&["status", "error_message"])
                        .map(J::text)
                        .unwrap_or_else(|| "Pinecone no dice cuál.".into()),
                )
                .objects(vec![i.name.clone()]),
            ),
            Some(s @ ("Scaling" | "Migrating")) => out.push(
                HealthCheck::new(
                    "read_capacity",
                    CONFIG,
                    format!(
                        "Los nodos de lectura del índice «{}» están cambiando ({s})",
                        i.name
                    ),
                    Severity::Info,
                )
                .objects(vec![i.name.clone()]),
            ),
            _ => {}
        }
        let st = stats_of(&i.name);
        let full = ["memory_fullness", "storage_fullness"]
            .iter()
            .filter_map(|k| st.and_then(|j| num(j, k)))
            .reduce(f64::max);
        if let Some(full) = full.filter(|f| *f >= READ_NODES_FULL) {
            out.push(
                HealthCheck::new(
                    "read_capacity",
                    SPACE,
                    format!("Los nodos de lectura del índice «{}» están al {} %", i.name, (full * 100.0).round()),
                    Severity::Warning,
                )
                .detail("Los nodos de lectura dedicados tienen memoria y disco fijos. Más shards (read_capacity.dedicated.manual.shards, con PATCH /indexes/<índice>) reparten los datos entre más nodos.")
                .objects(vec![i.name.clone()]),
            );
        }
    }

    // Backups.
    if let Some(backed) = f.backed_up {
        let without: Vec<String> = indexes
            .iter()
            .filter(|i| i.deployment != Deployment::Pod)
            .filter(|i| records(i).is_some_and(|n| n > 0))
            .filter(|i| !backed.contains(&i.name))
            .map(|i| i.name.clone())
            .collect();
        if without.is_empty() {
            out.push(HealthCheck::new(
                "no_backup",
                BACKUPS,
                "Los índices serverless con registros tienen backup",
                Severity::Ok,
            ));
        } else {
            let fix = without
                .iter()
                .map(|n| {
                    format!(
                        "POST /indexes/{}/backup-schedules\n{}",
                        seg(n),
                        obj(vec![
                            ("name", J::Str(format!("{n}-weekly"))),
                            (
                                "schedule",
                                obj(vec![
                                    ("type", J::Str("time-based".into())),
                                    ("frequency", J::Str("weekly".into())),
                                ]),
                            ),
                            (
                                "retention",
                                obj(vec![("expire_after_days", J::Num(30.into()))])
                            ),
                        ])
                        .pretty()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            out.push(
                HealthCheck::new("no_backup", BACKUPS, "Índices con registros y sin backup", Severity::Warning)
                    .detail("Estos índices serverless no tienen ningún backup ni un backup programado: un borrado o una carga equivocada no tiene vuelta atrás. El arreglo programa uno semanal, guardado 30 días.")
                    .objects(without)
                    .fix(fix),
            );
        }
    }

    // Pod indexes.
    let pods: Vec<String> = indexes
        .iter()
        .filter(|i| i.deployment == Deployment::Pod)
        .map(|i| i.name.clone())
        .collect();
    if !pods.is_empty() {
        out.push(
            HealthCheck::new("pod_indexes", CONFIG, "Índices de pods", Severity::Info)
                .detail("Pinecone mantiene los índices de pods para los proyectos que ya los tienen; los nuevos son serverless, que escalan solos y tienen backups. Para pasar uno, se hace una colección y se carga en un índice serverless.")
                .objects(pods),
        );
    }

    // Vector indexes that Pinecone can convert into document indexes.
    if f.documents_api {
        let convertible: Vec<(String, String)> = indexes
            .iter()
            .filter(|i| !i.document && i.ready)
            .filter_map(|i| {
                crate::jobs::convert_request(i)
                    .ok()
                    .map(|r| (i.name.clone(), r))
            })
            .collect();
        if !convertible.is_empty() {
            out.push(
                HealthCheck::new(
                    "convert_to_documents",
                    CONFIG,
                    "Índices de vectores que se pueden pasar a documentos",
                    Severity::Info,
                )
                .detail("Pinecone recomienda los índices de documentos (API 2026-07) para lo nuevo: campos con nombre, varios vectores, búsqueda de texto completo. La conversión crea un índice nuevo con los registros de este, que no cambia; su avance se ve en Programadas.")
                .objects(convertible.iter().map(|(n, _)| n.clone()).collect())
                .fix(
                    convertible
                        .into_iter()
                        .map(|(_, r)| r)
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                ),
            );
        }
    }

    // Empty indexes.
    let empty: Vec<String> = indexes
        .iter()
        .filter(|i| i.ready && records(i) == Some(0))
        .map(|i| i.name.clone())
        .collect();
    if !empty.is_empty() {
        out.push(
            HealthCheck::new("empty_index", SPACE, "Índices vacíos", Severity::Info)
                .detail("No tienen registros en ningún namespace. Si no se usan, borrarlos libera su lugar en el proyecto.")
                .objects(empty),
        );
    }

    // The API key over plain HTTP.
    if let Some(rest) = f.control.strip_prefix("http://") {
        let host = rest.split(['/', ':']).next().unwrap_or_default();
        if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[") {
            out.push(
                HealthCheck::new("plain_http", SECURITY, "La clave de API viaja sin cifrar", Severity::Critical)
                    .detail(format!("El plano de control ({}) es http://: la clave de API y los registros viajan sin TLS. Usá https:// salvo para Pinecone Local en esta máquina.", f.control)),
            );
        }
    }
    out
}

impl PineconeSession {
    pub(crate) async fn health(&self) -> dbine_driver::Result<Vec<HealthCheck>> {
        let indexes = self.list_indexes().await?;
        let (stats, _) = self.all_stats(&indexes).await;
        let backed_up = match self.control_pages("/backups").await {
            Ok(pages) => {
                let mut names: Vec<String> = pages
                    .iter()
                    .flat_map(|p| {
                        p.get("data")
                            .and_then(J::as_arr)
                            .unwrap_or_default()
                            .iter()
                            .filter_map(|b| b.get("source_index_name").map(J::text))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                for i in indexes
                    .iter()
                    .filter(|i| crate::jobs::backupable(i))
                    .take(crate::jobs::MAX_INDEXES)
                {
                    if self
                        .schedules_of(&i.name)
                        .await
                        .is_ok_and(|s| !s.is_empty())
                    {
                        names.push(i.name.clone());
                    }
                }
                Some(names)
            }
            Err(_) => None,
        };
        Ok(checks(&Facts {
            indexes: &indexes,
            stats: &stats,
            backed_up: backed_up.as_deref(),
            control: &self.control,
            documents_api: self.speaks_documents(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock;
    use dbine_driver::health::Severity;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn ix(s: &str) -> Arc<IndexInfo> {
        Arc::new(IndexInfo::parse(&j(s)))
    }

    fn find<'a>(c: &'a [HealthCheck], id: &str) -> Vec<&'a HealthCheck> {
        c.iter().filter(|h| h.id == id).collect()
    }

    #[test]
    fn pod_sizes_grow_to_x8() {
        assert_eq!(next_pod_size("p1.x1").as_deref(), Some("p1.x2"));
        assert_eq!(next_pod_size("s1.x2").as_deref(), Some("s1.x4"));
        assert_eq!(next_pod_size("p2.x4").as_deref(), Some("p2.x8"));
        assert_eq!(next_pod_size("p1.x8"), None);
        assert_eq!(next_pod_size("weird"), None);
    }

    #[test]
    fn the_findings_and_their_fixes() {
        let indexes = vec![
            ix(
                r#"{"name":"movies","host":"h","dimension":3,"metric":"cosine","spec":{"serverless":{"read_capacity":{"mode":"Dedicated","status":{"state":"Error","error_message":"quota"}}}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"disabled"}"#,
            ),
            ix(
                r#"{"name":"films","host":"h","dimension":8,"metric":"cosine","spec":{"pod":{"environment":"e","pod_type":"p1.x1","pods":1}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"enabled"}"#,
            ),
            ix(
                r#"{"name":"broken","host":"h","dimension":8,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":false,"state":"InitializationFailed"},"deletion_protection":"enabled"}"#,
            ),
            ix(
                r#"{"name":"empty","host":"h","dimension":8,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"enabled"}"#,
            ),
            ix(
                r#"{"name":"safe","host":"h","dimension":8,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"enabled"}"#,
            ),
        ];
        let stats = vec![
            (
                "movies".to_string(),
                j(
                    r#"{"namespaces":{"":{"vectorCount":10}},"totalVectorCount":10,"memory_fullness":0.85,"storage_fullness":0.2}"#,
                ),
            ),
            (
                "films".to_string(),
                j(
                    r#"{"namespaces":{"":{"vectorCount":10}},"totalVectorCount":10,"indexFullness":0.93}"#,
                ),
            ),
            (
                "empty".to_string(),
                j(r#"{"namespaces":{},"totalVectorCount":0}"#),
            ),
            (
                "safe".to_string(),
                j(r#"{"namespaces":{"":{"vectorCount":3}},"totalVectorCount":3}"#),
            ),
        ];
        let backed = vec!["safe".to_string()];
        let c = checks(&Facts {
            indexes: &indexes,
            stats: &stats,
            backed_up: Some(&backed),
            control: "https://api.pinecone.io",
            documents_api: true,
        });
        // A serverless vector index can become a document index: the fix
        // is Pinecone's conversion, into a new index.
        let conv = find(&c, "convert_to_documents");
        assert_eq!(conv[0].severity, Severity::Info);
        assert!(
            conv[0].objects.contains(&"safe".to_string())
                && !conv[0].objects.contains(&"films".to_string())
        );
        assert!(conv[0]
            .fix
            .as_deref()
            .unwrap()
            .contains("POST /indexes/safe/convert\n"));
        let state = find(&c, "index_state");
        assert_eq!(state.len(), 1);
        assert_eq!(state[0].severity, Severity::Critical);
        assert_eq!(state[0].objects, ["broken"]);

        let dp = find(&c, "deletion_protection");
        assert_eq!(dp[0].objects, ["movies"]);
        assert_eq!(
            dp[0].fix.as_deref(),
            Some("PATCH /indexes/movies\n{\n  \"deletion_protection\": \"enabled\"\n}")
        );

        let full = find(&c, "pod_fullness");
        assert_eq!(full[0].severity, Severity::Critical);
        assert_eq!(full[0].objects, ["films"]);
        assert!(full[0]
            .fix
            .as_deref()
            .unwrap()
            .contains("\"pod_type\": \"p1.x2\""));

        let rc = find(&c, "read_capacity");
        assert!(rc
            .iter()
            .any(|h| h.severity == Severity::Critical && h.detail.contains("quota")));
        assert!(rc
            .iter()
            .any(|h| h.severity == Severity::Warning && h.objects == ["movies"]));

        // Records and no backup: movies; safe has one; empty has nothing to keep.
        let nb = find(&c, "no_backup");
        assert_eq!(nb[0].objects, ["movies"]);
        assert!(nb[0]
            .fix
            .as_deref()
            .unwrap()
            .starts_with("POST /indexes/movies/backup-schedules\n"));

        assert_eq!(find(&c, "pod_indexes")[0].objects, ["films"]);
        assert_eq!(find(&c, "empty_index")[0].objects, ["empty"]);
        assert!(find(&c, "plain_http").is_empty());
        assert!(c
            .iter()
            .all(|h| !h.title.is_empty() && !h.category.is_empty()));
    }

    #[test]
    fn all_well_and_what_isnt_known() {
        let indexes = vec![ix(
            r#"{"name":"safe","host":"h","dimension":8,"metric":"cosine","spec":{"serverless":{}},"status":{"ready":true,"state":"Ready"},"deletion_protection":"enabled"}"#,
        )];
        let stats = vec![(
            "safe".to_string(),
            j(r#"{"namespaces":{"":{"vectorCount":3}},"totalVectorCount":3}"#),
        )];
        let c = checks(&Facts {
            indexes: &indexes,
            stats: &stats,
            backed_up: None,
            control: "http://pinecone.internal:5080",
            documents_api: false,
        });
        // Without API 2026-07 (Pinecone Local), no conversion is offered.
        assert!(find(&c, "convert_to_documents").is_empty());
        assert_eq!(find(&c, "index_state")[0].severity, Severity::Ok);
        // The backups weren't read: nothing said about them.
        assert!(find(&c, "no_backup").is_empty());
        assert_eq!(find(&c, "plain_http")[0].severity, Severity::Critical);
        // Pinecone Local, on this machine, is fine without TLS.
        let c = checks(&Facts {
            indexes: &indexes,
            stats: &stats,
            backed_up: None,
            control: "http://127.0.0.1:25076",
            documents_api: false,
        });
        assert!(find(&c, "plain_http").is_empty());
    }

    #[tokio::test]
    async fn the_session_reads_the_stats_and_the_backups() {
        let m = mock::serve(|host, r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/indexes") => (
                200,
                format!(r#"{{"indexes":[{}]}}"#, mock::serverless("movies", host)),
            ),
            ("POST", "/describe_index_stats") => (
                200,
                r#"{"namespaces":{"":{"vectorCount":2}},"totalVectorCount":2}"#.into(),
            ),
            ("GET", "/backups?limit=100") => (200, r#"{"data":[]}"#.into()),
            ("GET", "/indexes/movies/backup-schedules?limit=100") => (200, r#"{"data":[]}"#.into()),
            _ => (404, "Not Found".into()),
        })
        .await;
        let s = m.session(false, None).await;
        let c = s.health().await.unwrap();
        assert_eq!(find(&c, "no_backup")[0].objects, ["movies"]);
        assert_eq!(find(&c, "deletion_protection")[0].objects, ["movies"]);
    }
}
