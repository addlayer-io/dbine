//! "Chequeo de salud" of a Milvus database
//! ([`dbine_driver::Session::health_checks`]), each finding with the console
//! requests that fix it where there's a fix:
//!
//! - collections that aren't loaded (they can't be queried) or are still
//!   loading, and vectors without an index (the collection can't load);
//! - indexes whose build failed (dropped and made again), and indexes with
//!   many entities still waiting for their build (a flush seals them);
//! - the database's forced denials of writes or reads, and its quotas;
//! - memory and disk near their ceiling;
//! - no authentication, credentials over plain HTTP, or root's factory
//!   password;
//! - with the management port, components with an error and the
//!   metastore or message queue reported unhealthy.

use crate::collection::{Collection, Index};
use crate::PREFIX;
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver_elasticsearch::json::{Obj, J};

const CONFIG: &str = "Configuración";
const PERFORMANCE: &str = "Rendimiento";
const MEMORY: &str = "Memoria";
const SECURITY: &str = "Seguridad";
const SPACE: &str = "Espacio";
const AVAILABILITY: &str = "Disponibilidad";

/// Collections whose description and indexes are read, at most.
pub const MAX_COLLECTIONS: usize = 200;
/// Entities waiting for an index from which it's worth a look.
pub const PENDING: u64 = 10_000;

/// How the connection signs in.
#[derive(Debug, Clone, Default)]
pub struct Auth {
    /// It sends a user or a key.
    pub credentials: bool,
    /// Over https.
    pub https: bool,
    /// It's root with the factory password (`Milvus`).
    pub factory_root: bool,
    /// The management port is set and over plain http.
    pub admin_plain_http: bool,
}

/// What the checks look at.
#[derive(Default)]
pub struct Facts<'a> {
    pub database: &'a str,
    /// Each collection with its indexes.
    pub collections: &'a [(Collection, Vec<Index>)],
    /// Collections in the database (`collections` may hold fewer).
    pub total_collections: usize,
    /// The database's properties.
    pub properties: &'a [(String, String)],
    /// `quotacenter/describe`'s data.
    pub quota: Option<&'a J>,
    /// `/api/v1/_cluster/info`, with the management port.
    pub cluster: Option<&'a J>,
    /// `/api/v1/_cluster/dependencies`, with the management port.
    pub dependencies: Option<&'a J>,
    pub auth: Auth,
}

fn request(endpoint: &str, body: Obj) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", J::Obj(body).pretty())
}

fn name(c: &str) -> (String, J) {
    ("collectionName".into(), J::Str(c.into()))
}

/// The findings.
pub fn checks(f: &Facts) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    loading(&mut out, f);
    indexes(&mut out, f);
    denials(&mut out, f);
    machine(&mut out, f);
    security(&mut out, &f.auth);
    components(&mut out, f);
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

/// The vectors of `c` without an index.
fn unindexed<'a>(c: &'a Collection, ix: &[Index]) -> Vec<&'a crate::collection::Field> {
    c.fields
        .iter()
        .filter(|f| f.is_vector() && !ix.iter().any(|i| i.field == f.name))
        .collect()
}

fn loading(out: &mut Vec<HealthCheck>, f: &Facts) {
    let mut not_loaded = Vec::new();
    let mut fixes = Vec::new();
    let mut still = Vec::new();
    let mut no_index = Vec::new();
    let mut index_fixes = Vec::new();
    for (c, ix) in f.collections {
        let missing = unindexed(c, ix);
        if !missing.is_empty() {
            no_index.push(c.name.clone());
            let params: Vec<J> = missing
                .iter()
                .map(|v| {
                    let metric = match v.ty.as_str() {
                        "BinaryVector" => "HAMMING",
                        // BM25's output is searched by BM25.
                        "SparseFloatVector" if v.function_output => "BM25",
                        "SparseFloatVector" => "IP",
                        _ => "L2",
                    };
                    J::Obj(vec![
                        ("fieldName".into(), J::Str(v.name.clone())),
                        ("indexName".into(), J::Str(v.name.clone())),
                        ("metricType".into(), J::Str(metric.into())),
                        ("indexType".into(), J::Str("AUTOINDEX".into())),
                    ])
                })
                .collect();
            index_fixes.push(request(
                "indexes/create",
                vec![name(&c.name), ("indexParams".into(), J::Arr(params))],
            ));
            continue;
        }
        match c.load.as_str() {
            "LoadStateNotLoad" => {
                not_loaded.push(c.name.clone());
                fixes.push(request("collections/load", vec![name(&c.name)]));
            }
            "LoadStateLoading" => still.push(c.name.clone()),
            _ => {}
        }
    }
    if !no_index.is_empty() {
        out.push(
            HealthCheck::new(
                "vectors_without_index",
                CONFIG,
                format!("{} colecciones con vectores sin índice", no_index.len()),
                Severity::Warning,
            )
            .detail("Milvus no carga una colección mientras alguno de sus vectores no tenga índice, y sin cargarla no se consulta ni se busca. La corrección crea AUTOINDEX (Milvus elige el algoritmo) con L2, HAMMING para vectores binarios o IP para los dispersos; si buscás por otra distancia, cambiala antes de correrla.")
            .objects(no_index)
            .fix(index_fixes.join("\n\n")),
        );
    }
    if !not_loaded.is_empty() {
        out.push(
            HealthCheck::new(
                "collections_not_loaded",
                PERFORMANCE,
                format!("{} colecciones sin cargar", not_loaded.len()),
                Severity::Info,
            )
            .detail("Milvus consulta y busca solo en colecciones cargadas en memoria: estas responden con error hasta cargarlas. Si no se usan, está bien así (cargar ocupa memoria hasta collections/release).")
            .objects(not_loaded)
            .fix(fixes.join("\n\n")),
        );
    }
    if !still.is_empty() {
        out.push(
            HealthCheck::new(
                "collections_loading",
                PERFORMANCE,
                format!("{} colecciones cargándose", still.len()),
                Severity::Info,
            )
            .detail("Milvus las está cargando en memoria; mientras tanto no responden consultas. Si no termina, mirá la memoria del servidor y el log del nodo de consultas.")
            .objects(still),
        );
    }
}

fn indexes(out: &mut Vec<HealthCheck>, f: &Facts) {
    let mut failed = Vec::new();
    let mut reasons = Vec::new();
    let mut fixes = Vec::new();
    let mut pending = Vec::new();
    let mut flushes = Vec::new();
    for (c, ix) in f.collections {
        for i in ix {
            if i.state == "Failed" {
                failed.push(format!("{}.{}", c.name, i.name));
                if let Some(r) = &i.fail_reason {
                    reasons.push(format!("{}.{}: {r}", c.name, i.name));
                }
                let mut entry: Obj = vec![
                    ("fieldName".into(), J::Str(i.field.clone())),
                    ("indexName".into(), J::Str(i.name.clone())),
                ];
                if let Some(m) = &i.metric {
                    entry.push(("metricType".into(), J::Str(m.clone())));
                }
                entry.push(("indexType".into(), J::Str(i.index_type.clone())));
                if !i.params.is_empty() {
                    entry.push(("params".into(), J::Obj(i.params.clone())));
                }
                let mut fix = Vec::new();
                if c.load == "LoadStateLoaded" {
                    fix.push(request("collections/release", vec![name(&c.name)]));
                }
                fix.push(request(
                    "indexes/drop",
                    vec![name(&c.name), ("indexName".into(), J::Str(i.name.clone()))],
                ));
                fix.push(request(
                    "indexes/create",
                    vec![
                        name(&c.name),
                        ("indexParams".into(), J::Arr(vec![J::Obj(entry)])),
                    ],
                ));
                if c.load == "LoadStateLoaded" {
                    fix.push(request("collections/load", vec![name(&c.name)]));
                }
                fixes.push(fix.join("\n\n"));
            } else if i.pending_rows.unwrap_or(0) >= PENDING {
                pending.push(format!(
                    "{}.{} ({} de {})",
                    c.name,
                    i.name,
                    i.pending_rows.unwrap_or(0),
                    i.total_rows.unwrap_or(0)
                ));
                let req = request("collections/flush", vec![name(&c.name)]);
                if !flushes.contains(&req) {
                    flushes.push(req);
                }
            }
        }
    }
    if !failed.is_empty() {
        let mut detail = String::from("La construcción de estos índices falló: hasta que se arme, las búsquedas por ese campo no lo usan (o la colección no carga). Suele ser falta de disco o de memoria en el nodo que indexa, o parámetros que el tipo de índice no acepta. La corrección lo borra y lo crea de nuevo con los mismos parámetros.");
        if !reasons.is_empty() {
            // On a line of its own: the first is translated as is.
            detail.push_str(&format!("\nLo que dice Milvus: {}.", reasons.join("; ")));
        }
        out.push(
            HealthCheck::new(
                "indexes_failed",
                PERFORMANCE,
                format!("{} índices fallidos", failed.len()),
                Severity::Critical,
            )
            .detail(detail)
            .objects(failed)
            .fix(fixes.join("\n\n")),
        );
    }
    if !pending.is_empty() {
        out.push(
            HealthCheck::new(
                "indexes_pending",
                PERFORMANCE,
                format!("{} índices con muchas entidades sin indexar", pending.len()),
                Severity::Warning,
            )
            .detail(format!("Esas entidades (desde {PENDING} por índice) están en segmentos que todavía no se indexaron: las búsquedas las recorren por fuerza bruta, más lento. Milvus las indexa cuando sella cada segmento; un flush sella los que están creciendo y adelanta la construcción."))
            .objects(pending)
            .fix(flushes.join("\n\n")),
        );
    }
}

fn denials(out: &mut Vec<HealthCheck>, f: &Facts) {
    let prop = |k: &str| {
        f.properties
            .iter()
            .find(|(p, _)| p == k)
            .map(|(_, v)| v.as_str())
    };
    let db = f.database;
    // Each detail is a whole sentence, so each one is translated as is.
    let cases = [
        (
            "database.force.deny.writing",
            "deny_writing",
            "La base rechaza todas las escrituras",
            format!("La propiedad database.force.deny.writing de «{db}» está en true: Milvus rechaza los inserts, upserts y borrados en todas sus colecciones. Si fue por un mantenimiento que ya terminó, volvela a false."),
        ),
        (
            "database.force.deny.reading",
            "deny_reading",
            "La base rechaza todas las lecturas",
            format!("La propiedad database.force.deny.reading de «{db}» está en true: Milvus rechaza las consultas y búsquedas en todas sus colecciones. Si fue por un mantenimiento que ya terminó, volvela a false."),
        ),
    ];
    for (key, id, title, detail) in cases {
        if prop(key) == Some("true") {
            out.push(
                HealthCheck::new(id, CONFIG, title, Severity::Warning)
                    .detail(detail)
                    .objects(vec![db.to_string()])
                    .fix(request(
                        "databases/alter",
                        vec![
                            ("dbName".into(), J::Str(db.into())),
                            (
                                "properties".into(),
                                J::Obj(vec![(key.into(), J::Str("false".into()))]),
                            ),
                        ],
                    )),
            );
        }
    }
}

fn num(v: Option<&J>) -> Option<f64> {
    crate::monitor::num(v)
}

fn machine(out: &mut Vec<HealthCheck>, f: &Facts) {
    let Some(J::Obj(nodes)) = f.quota.and_then(|q| q.get("QueryNodeMetrics")) else {
        return;
    };
    let Some(hms) = nodes.first().and_then(|(_, n)| n.get("Hms")) else {
        return;
    };
    let share = |used: &str, total: &str| {
        num(hms.get(used))
            .zip(num(hms.get(total)).filter(|t| *t > 0.0))
            .map(|(u, t)| u / t * 100.0)
    };
    if let Some(m) = share("memory_usage", "memory").filter(|m| *m >= 90.0) {
        out.push(
            HealthCheck::new("memory_high", MEMORY, format!("Memoria al {m:.0} %"), Severity::Warning)
                .detail("El nodo de consultas está cerca de su memoria: cargar otra colección o seguir escribiendo puede fallar, y Milvus empieza a rechazar escrituras al llegar a su cuota (quotaAndLimits.limitWriting.memProtection). Liberá colecciones que no se consultan (collections/release), usá índices en disco (DISKANN) o mmap, o dale más memoria."),
        );
    }
    if let Some(d) = share("disk_usage", "disk").filter(|d| *d >= 90.0) {
        out.push(
            HealthCheck::new("disk_high", SPACE, format!("Disco al {d:.0} %"), Severity::Warning)
                .detail("El disco local de Milvus está casi lleno: la caché de segmentos, los índices en disco y, con almacenamiento local, los datos dejan de entrar. Liberá espacio o agrandá el volumen."),
        );
    }
}

fn security(out: &mut Vec<HealthCheck>, a: &Auth) {
    if !a.credentials {
        out.push(
            HealthCheck::new("no_auth", SECURITY, "El servidor no pide usuario ni contraseña", Severity::Warning)
                .detail("Cualquiera que llegue al puerto puede leer, cambiar y borrar todo. Activá la autorización en milvus.yaml (common.security.authorizationEnabled: true), reiniciá el servidor y entrá como root para crear los usuarios y roles.")
                .fix("# En milvus.yaml (o con la variable COMMON_SECURITY_AUTHORIZATIONENABLED=true):\n# common:\n#   security:\n#     authorizationEnabled: true"),
        );
        return;
    }
    if !a.https {
        out.push(
            HealthCheck::new("plain_http", SECURITY, "Las credenciales viajan sin cifrar", Severity::Warning)
                .detail("La conexión usa http: el usuario y la contraseña (o la clave) van legibles por la red. Activá TLS en el servidor (common.security.tlsMode) y conectate con https."),
        );
    }
    if a.admin_plain_http {
        out.push(
            HealthCheck::new("admin_plain_http", SECURITY, "El puerto de administración no está cifrado", Severity::Warning)
                .detail("El puerto de administración (métricas) usa http. DBine no le manda el usuario ni la contraseña, porque Milvus no los pide ahí, pero las métricas, los clientes conectados y las consultas lentas van legibles por la red, y cualquiera que llegue al puerto los lee. Limitá quién llega a él o ponelo detrás de un proxy con TLS y escribí su URL https en la conexión."),
        );
    }
    if a.factory_root {
        out.push(
            HealthCheck::new("root_factory_password", SECURITY, "root tiene la contraseña de fábrica", Severity::Critical)
                .detail("La contraseña de root es «Milvus», la que trae cualquier instalación: cualquiera que la sepa administra el servidor. Cambiala; Milvus pide la actual para hacerlo.")
                .objects(vec!["root".into()])
                .fix(request(
                    "users/update_password",
                    vec![
                        ("userName".into(), J::Str("root".into())),
                        ("password".into(), J::Str("Milvus".into())),
                        ("newPassword".into(), J::Str("<la nueva contraseña>".into())),
                    ],
                )),
        );
    }
}

fn components(out: &mut Vec<HealthCheck>, f: &Facts) {
    let failing: Vec<String> = f
        .cluster
        .and_then(|c| c.get("nodes_info"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|n| n.get("infos"))
        .filter(|i| i.get("has_error").and_then(J::as_bool) == Some(true))
        .map(|i| {
            format!(
                "{}: {}",
                i.get("name").map(J::text).unwrap_or_default(),
                i.get("error_reason").map(J::text).unwrap_or_default()
            )
        })
        .collect();
    if !failing.is_empty() {
        out.push(
            HealthCheck::new(
                "components_error",
                AVAILABILITY,
                format!("{} componentes con error", failing.len()),
                Severity::Critical,
            )
            .detail(format!(
                "Milvus informa estos errores en sus componentes: {}. Mirá su log.",
                failing.join("; ")
            ))
            .objects(failing),
        );
    }
    if let Some(deps) = f.dependencies {
        for key in ["metastore", "mq"] {
            let Some(d) = deps.get(key) else { continue };
            if d.get("health_status").and_then(J::as_bool) == Some(false) {
                let why = d.get("unhealthy_reason").map(J::text).unwrap_or_default();
                // Whole sentences per component, each translated as is.
                let (title, detail) = if key == "metastore" {
                    (
                        "Milvus ve mal el metastore (etcd)",
                        format!("Sin el metastore (etcd), Milvus no guarda cambios ni coordina sus componentes. Lo que dice: {why}"),
                    )
                } else {
                    (
                        "Milvus ve mal la cola de mensajes",
                        format!("Sin la cola de mensajes, Milvus no guarda cambios ni coordina sus componentes. Lo que dice: {why}"),
                    )
                };
                out.push(
                    HealthCheck::new(
                        &format!("{key}_unhealthy"),
                        AVAILABILITY,
                        title,
                        Severity::Critical,
                    )
                    .detail(detail),
                );
            }
        }
    }
}

impl crate::MilvusSession {
    pub(crate) async fn health(&self, database: &str) -> dbine_driver::Result<Vec<HealthCheck>> {
        let database = if database.trim().is_empty() {
            self.database.clone()
        } else {
            database.to_string()
        };
        let list = self
            .send(&format!("{PREFIX}/collections/list"), "{}", &database)
            .await?;
        let mut names: Vec<String> = list
            .get("data")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .map(J::text)
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        let mut collections = Vec::new();
        for n in names.iter().take(MAX_COLLECTIONS) {
            let body = crate::named(n).compact();
            let Ok(d) = self
                .send(&format!("{PREFIX}/collections/describe"), &body, &database)
                .await
            else {
                continue;
            };
            let c = Collection::parse(n, d.get("data").unwrap_or(&J::Null));
            let mut ix = Vec::new();
            if let Ok(l) = self
                .send(&format!("{PREFIX}/indexes/list"), &body, &database)
                .await
            {
                for i in l.get("data").and_then(J::as_arr).unwrap_or_default() {
                    let b = J::Obj(vec![name(n), ("indexName".into(), J::Str(i.text()))]);
                    if let Ok(d) = self
                        .send(
                            &format!("{PREFIX}/indexes/describe"),
                            &b.compact(),
                            &database,
                        )
                        .await
                    {
                        ix.extend(crate::collection::parse_indexes(
                            d.get("data").unwrap_or(&J::Null),
                        ));
                    }
                }
            }
            collections.push((c, ix));
        }
        let properties = self
            .data(
                "databases/describe",
                &J::Obj(vec![("dbName".into(), J::Str(database.clone()))]),
            )
            .await
            .map(|d| crate::properties::pairs(&d))
            .unwrap_or_default();
        let quota = self.quota().await.ok();
        let (cluster, dependencies) = if self.admin.is_some() {
            (
                self.admin_json("_cluster/info").await.ok(),
                self.admin_json("_cluster/dependencies").await.ok(),
            )
        } else {
            (None, None)
        };
        Ok(checks(&Facts {
            database: &database,
            collections: &collections,
            total_collections: names.len(),
            properties: &properties,
            quota: quota.as_ref(),
            cluster: cluster.as_ref(),
            dependencies: dependencies.as_ref(),
            auth: Auth {
                credentials: self.authenticated,
                https: self.base.starts_with("https://"),
                factory_root: self.factory_root,
                admin_plain_http: self.admin.as_ref().is_some_and(|p| p.plain_http()),
            },
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coll(load: &str, fields: &str) -> Collection {
        let mut c = Collection::parse(
            "docs",
            &J::parse(&format!(r#"{{"collectionName":"docs","fields":{fields}}}"#)).unwrap(),
        );
        c.load = load.into();
        c
    }

    const FIELDS: &str = r#"[{"name":"id","type":"Int64","primaryKey":true},{"name":"v","type":"FloatVector","params":[{"key":"dim","value":"4"}]}]"#;

    fn ix(state: &str, pending: u64, reason: Option<&str>) -> Index {
        Index {
            name: "v_hnsw".into(),
            field: "v".into(),
            index_type: "HNSW".into(),
            metric: Some("COSINE".into()),
            params: vec![("M".into(), J::Num(8.into()))],
            state: state.into(),
            total_rows: Some(50_000),
            pending_rows: Some(pending),
            fail_reason: reason.map(str::to_string),
            ..Default::default()
        }
    }

    fn by_id<'a>(c: &'a [HealthCheck], id: &str) -> &'a HealthCheck {
        c.iter()
            .find(|x| x.id == id)
            .unwrap_or_else(|| panic!("no {id}: {:?}", c.iter().map(|x| &x.id).collect::<Vec<_>>()))
    }

    fn auth() -> Auth {
        Auth {
            credentials: true,
            https: true,
            factory_root: false,
            admin_plain_http: false,
        }
    }

    #[test]
    fn collections_that_arent_loaded_or_have_no_index() {
        let cols = vec![
            (
                coll("LoadStateNotLoad", FIELDS),
                vec![ix("Finished", 0, None)],
            ),
            (coll("LoadStateNotLoad", FIELDS), vec![]),
        ];
        let c = checks(&Facts {
            database: "default",
            collections: &cols,
            total_collections: 2,
            auth: auth(),
            ..Default::default()
        });
        let nl = by_id(&c, "collections_not_loaded");
        assert_eq!(nl.severity, Severity::Info);
        assert!(nl
            .fix
            .as_deref()
            .unwrap()
            .starts_with("POST /v2/vectordb/collections/load"));
        let ni = by_id(&c, "vectors_without_index");
        assert_eq!(ni.severity, Severity::Warning);
        let fix = ni.fix.as_deref().unwrap();
        assert!(
            fix.contains("indexes/create") && fix.contains("AUTOINDEX") && fix.contains("\"L2\""),
            "{fix}"
        );
        assert!(!c.iter().any(|x| x.id == "collections_partial"));
    }

    #[test]
    fn failed_and_pending_indexes() {
        let cols = vec![
            (
                coll("LoadStateLoaded", FIELDS),
                vec![ix("Failed", 0, Some("sin disco"))],
            ),
            (
                coll("LoadStateLoaded", FIELDS),
                vec![ix("Finished", 20_000, None)],
            ),
        ];
        let c = checks(&Facts {
            database: "default",
            collections: &cols,
            total_collections: 5,
            auth: auth(),
            ..Default::default()
        });
        let failed = by_id(&c, "indexes_failed");
        assert_eq!(failed.severity, Severity::Critical);
        assert_eq!(
            failed.detail.lines().last(),
            Some("Lo que dice Milvus: docs.v_hnsw: sin disco.")
        );
        let fix = failed.fix.as_deref().unwrap();
        let order: Vec<&str> = fix.lines().filter(|l| l.starts_with("POST")).collect();
        assert_eq!(
            order,
            [
                "POST /v2/vectordb/collections/release",
                "POST /v2/vectordb/indexes/drop",
                "POST /v2/vectordb/indexes/create",
                "POST /v2/vectordb/collections/load"
            ]
        );
        assert!(fix.contains("\"M\": 8"), "{fix}");
        let pending = by_id(&c, "indexes_pending");
        assert!(pending.objects[0].contains("20000 de 50000"));
        assert!(pending
            .fix
            .as_deref()
            .unwrap()
            .contains("collections/flush"));
        assert_eq!(by_id(&c, "collections_partial").severity, Severity::Info);
    }

    #[test]
    fn denials_machine_security_and_components() {
        let props = vec![(
            "database.force.deny.writing".to_string(),
            "true".to_string(),
        )];
        let quota = J::parse(r#"{"QueryNodeMetrics":{"1":{"Hms":{"memory":100,"memory_usage":95,"disk":10,"disk_usage":1}}}}"#).unwrap();
        let cluster = J::parse(r#"{"nodes_info":[{"infos":{"name":"querynode1","has_error":true,"error_reason":"sin memoria"}}]}"#).unwrap();
        let deps = J::parse(r#"{"metastore":{"health_status":false,"unhealthy_reason":"etcd caído"},"mq":{"health_status":true}}"#).unwrap();
        let c = checks(&Facts {
            database: "ventas",
            properties: &props,
            quota: Some(&quota),
            cluster: Some(&cluster),
            dependencies: Some(&deps),
            auth: Auth {
                credentials: true,
                https: false,
                factory_root: true,
                admin_plain_http: true,
            },
            ..Default::default()
        });
        let w = by_id(&c, "deny_writing");
        assert!(
            w.detail
                .contains("Milvus rechaza los inserts, upserts y borrados"),
            "{}",
            w.detail
        );
        assert!(w
            .fix
            .as_deref()
            .unwrap()
            .contains(r#""database.force.deny.writing": "false""#));
        assert!(!c.iter().any(|x| x.id == "deny_reading"));
        assert!(by_id(&c, "memory_high").title.contains("95"));
        assert!(!c.iter().any(|x| x.id == "disk_high"));
        assert!(c.iter().any(|x| x.id == "plain_http"));
        assert_eq!(by_id(&c, "admin_plain_http").severity, Severity::Warning);
        assert_eq!(
            by_id(&c, "root_factory_password").severity,
            Severity::Critical
        );
        assert!(by_id(&c, "components_error").detail.contains("sin memoria"));
        assert_eq!(
            by_id(&c, "metastore_unhealthy").title,
            "Milvus ve mal el metastore (etcd)"
        );
        assert!(by_id(&c, "metastore_unhealthy")
            .detail
            .contains("etcd caído"));
        assert!(!c.iter().any(|x| x.id == "mq_unhealthy"));
        // Without credentials: that, and nothing about them.
        let c = checks(&Facts {
            database: "default",
            ..Default::default()
        });
        assert!(by_id(&c, "no_auth")
            .fix
            .as_deref()
            .unwrap()
            .contains("authorizationEnabled"));
        assert!(!c.iter().any(|x| x.id == "plain_http"));
        // Over https, and with the management port over https or not set.
        let c = checks(&Facts {
            database: "default",
            auth: auth(),
            ..Default::default()
        });
        assert!(!c
            .iter()
            .any(|x| x.id == "plain_http" || x.id == "admin_plain_http"));
        // The management port over http, with the rest over https.
        let c = checks(&Facts {
            database: "default",
            auth: Auth {
                admin_plain_http: true,
                ..auth()
            },
            ..Default::default()
        });
        assert!(!c.iter().any(|x| x.id == "plain_http"));
        assert!(c.iter().any(|x| x.id == "admin_plain_http"));
    }
}
