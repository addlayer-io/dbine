//! "Chequeo de salud" findings of a Qdrant server
//! ([`dbine_driver::Session::health_checks`]), each with the console
//! requests that fix it where there's a fix:
//!
//! - what Qdrant itself reports in `GET /issues` (a payload field that
//!   slows filtered searches down for want of an index, too many
//!   collections), with the request it proposes;
//! - each collection's status (red, grey: optimizations pending until an
//!   update; yellow: optimizing), its optimizer's error and its warnings;
//! - vector indexing or the optimizer turned off on a big collection;
//! - payload fields of a big collection without an index, and indexes on a
//!   field no point has;
//! - vectors kept in memory without quantization, and all the vectors in
//!   memory against the machine's memory (on disk is the fix);
//! - no API key, or one sent over plain HTTP; quotas over their limit; and,
//!   in a cluster, dead replicas and collections without replicas.

use crate::config;
use crate::permissions::Credential;
use dbine_driver::health::{HealthCheck, Severity};
use dbine_driver_elasticsearch::json::J;

const CONFIG: &str = "Configuración";
const PERFORMANCE: &str = "Rendimiento";
const MEMORY: &str = "Memoria";
const SECURITY: &str = "Seguridad";
const REPLICATION: &str = "Replicación";
const SPACE: &str = "Espacio";

/// Collections whose info is read, at most.
pub const MAX_COLLECTIONS: usize = 200;
/// Collections whose payload is sampled, at most.
pub const MAX_SAMPLED: usize = 50;
/// Points from which filtering on a field without an index is worth a look.
pub const BIG: u64 = 10_000;
/// Raw vectors in memory from which quantizing them is worth it.
const QUANTIZE_FROM: f64 = 1024.0 * 1024.0 * 1024.0;

/// What the checks look at.
pub struct Facts<'a> {
    /// The `result` of `GET /issues`.
    pub issues: Option<&'a J>,
    /// `(name, result of GET /collections/<c>)`.
    pub collections: &'a [(String, J)],
    /// The payload sample (points of a scroll) of the big collections.
    pub samples: &'a [(String, Vec<J>)],
    /// The `result` of `GET /telemetry?details_level=2`.
    pub telemetry: Option<&'a J>,
    /// `(name, result of GET /collections/<c>/cluster)`, in a cluster.
    pub clusters: &'a [(String, J)],
    pub credential: &'a Credential,
    /// The server's URL.
    pub base: &'a str,
    /// Collections on the server (`collections` may hold fewer).
    pub total_collections: usize,
}

/// The findings.
pub fn checks(f: &Facts) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    if let Some(issues) = f.issues {
        reported(&mut out, issues);
    }
    statuses(&mut out, f.collections);
    switched_off(&mut out, f.collections);
    payload_indexes(&mut out, f.collections, f.samples);
    vector_memory(&mut out, f);
    key(&mut out, f.credential, f.base);
    quotas(&mut out, f.telemetry);
    cluster(&mut out, f);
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

impl crate::QdrantSession {
    /// Reads what the checks look at: `/issues`, each collection's info
    /// (the first [`MAX_COLLECTIONS`]), a payload sample of the big ones,
    /// the telemetry and, in a cluster, each collection's shards.
    pub(crate) async fn health(&self) -> dbine_driver::Result<Vec<HealthCheck>> {
        let issues = self.get("/issues").await.ok();
        let list = self.get("/collections").await?;
        let mut names: Vec<String> = list
            .get("collections")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|c| c.get("name").map(J::text))
            .collect();
        names.sort_by_key(|n| n.to_lowercase());
        let mut collections = Vec::new();
        for n in names.iter().take(MAX_COLLECTIONS) {
            if let Ok(info) = self.collection_info(n).await {
                collections.push((n.clone(), info));
            }
        }
        let mut samples = Vec::new();
        for (n, _) in collections
            .iter()
            .filter(|(_, i)| config::points(i) >= BIG)
            .take(MAX_SAMPLED)
        {
            if let Ok(points) = self.sample(n).await {
                samples.push((n.clone(), points));
            }
        }
        let telemetry = self.get("/telemetry?details_level=2").await.ok();
        let clustered = telemetry
            .as_ref()
            .and_then(|t| t.at(&["cluster", "enabled"]))
            .and_then(J::as_bool)
            == Some(true);
        let mut clusters = Vec::new();
        if clustered {
            for (n, _) in &collections {
                let path = format!("{}/cluster", collection_path(n));
                if let Ok(info) = self.get(&path).await {
                    clusters.push((n.clone(), info));
                }
            }
        }
        Ok(checks(&Facts {
            issues: issues.as_ref(),
            collections: &collections,
            samples: &samples,
            telemetry: telemetry.as_ref(),
            clusters: &clusters,
            credential: &self.credential,
            base: &self.base,
            total_collections: names.len(),
        }))
    }
}

/// A console request: its line and its body, pretty.
fn request(method: &str, path: &str, body: Option<&J>) -> String {
    match body {
        Some(b) => format!("{method} {path}\n{}", b.pretty()),
        None => format!("{method} {path}"),
    }
}

/// `{"key": value}`.
fn obj(key: &str, value: J) -> J {
    J::Obj(vec![(key.to_string(), value)])
}

fn collection_path(name: &str) -> String {
    format!("/collections/{}", crate::collection::seg(name))
}

/// The request one of Qdrant's solutions proposes, if it's a plain one.
fn action(solution: &J) -> Option<String> {
    let a = solution.get("action")?;
    let method = a.get("method")?.as_str()?.to_ascii_uppercase();
    let uri = a.get("uri")?.as_str()?;
    let plain = |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_control() || c.is_whitespace());
    if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE")
        || !uri.starts_with('/')
        || !plain(uri)
    {
        return None;
    }
    // Waits, so what the script runs next finds the change made.
    let uri = if method != "GET" && !uri.contains('?') {
        format!("{uri}?wait=true")
    } else {
        uri.to_string()
    };
    Some(request(
        &method,
        &uri,
        a.get("body").filter(|b| !matches!(b, J::Null)),
    ))
}

/// `# ` before every line.
fn commented(text: &str) -> String {
    text.lines()
        .map(|l| format!("# {}", l.trim_start()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// What `GET /issues` reports.
fn reported(out: &mut Vec<HealthCheck>, issues: &J) {
    let list = issues.get("issues").and_then(J::as_arr).unwrap_or_default();
    if list.is_empty() {
        out.push(
            HealthCheck::new("issues", CONFIG, "Qdrant no informa problemas", Severity::Ok)
                .detail("Qdrant anota en /issues lo que ve mal mientras trabaja: campos sin índice que hacen lentas las búsquedas con filtro, demasiadas colecciones…"),
        );
        return;
    }
    for issue in list {
        let Some(id) = issue.get("id").and_then(J::as_str) else {
            continue;
        };
        let description = issue.get("description").map(J::text).unwrap_or_default();
        let collection = issue
            .get("related_collection")
            .and_then(J::as_str)
            .map(str::to_string);
        let solution = issue.get("solution");
        let fix = solution.and_then(|s| {
            if let Some(one) = s.get("immediate") {
                return action(one);
            }
            let choices: Vec<String> = s
                .get("immediate_choice")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(action)
                .collect();
            let (first, rest) = choices.split_first()?;
            let mut text = first.clone();
            for other in rest {
                text.push_str(&format!("\n\n# O bien:\n{}", commented(other)));
            }
            Some(text)
        });
        let advice = solution
            .and_then(|s| s.get("refactor"))
            .and_then(J::as_str)
            .map(str::to_string);
        let kind = id.split('/').next().unwrap_or(id);
        let check = match kind {
            "UNINDEXED_FIELD" => {
                let field = id.splitn(3, '/').nth(2).unwrap_or_default();
                let coll = collection.clone().unwrap_or_default();
                HealthCheck::new(
                    &format!("issue:{id}"),
                    PERFORMANCE,
                    format!("El campo «{field}» de «{coll}» no tiene índice y hace lentas búsquedas con filtro"),
                    Severity::Warning,
                )
                .detail(format!("Qdrant vio búsquedas que filtran por este campo y tardaron más de lo normal porque tuvo que revisar cada punto. Un índice de payload acelera esos filtros; mientras se arma, la colección sigue respondiendo. Lo que dice Qdrant: {description}"))
            }
            "TOO_MANY_COLLECTIONS" => HealthCheck::new(
                &format!("issue:{id}"),
                CONFIG,
                "Demasiadas colecciones en el servidor",
                Severity::Warning,
            )
            .detail(format!(
                "Cada colección tiene sus propios segmentos, índices y archivos abiertos: muchas colecciones chicas gastan más memoria y CPU que una con un campo por cliente (multitenencia con un índice de payload is_tenant). Lo que dice Qdrant: {description}{}",
                advice.as_deref().map(|a| format!(" {a}")).unwrap_or_default()
            )),
            _ => HealthCheck::new(&format!("issue:{id}"), CONFIG, description.clone(), Severity::Warning)
                .detail(advice.unwrap_or_default()),
        };
        let check = check.objects(collection.into_iter().collect());
        out.push(match fix {
            Some(fix) => check.fix(fix),
            None => check,
        });
    }
}

/// Each collection's status, its optimizer's error and its warnings.
fn statuses(out: &mut Vec<HealthCheck>, collections: &[(String, J)]) {
    let with = |status: &str| -> Vec<String> {
        collections
            .iter()
            .filter(|(_, i)| i.get("status").and_then(J::as_str) == Some(status))
            .map(|(n, _)| n.clone())
            .collect()
    };
    let (red, grey, yellow) = (with("red"), with("grey"), with("yellow"));
    if !red.is_empty() {
        out.push(
            HealthCheck::new(
                "collections_red",
                CONFIG,
                format!("{} colecciones en rojo", red.len()),
                Severity::Critical,
            )
            .detail("Una operación de la colección falló y no se recuperó: puede que no acepte escrituras o que falten datos en las búsquedas. Mirá el error del optimizador y el log del servidor; suele ser falta de disco o de memoria.")
            .objects(red),
        );
    }
    if !grey.is_empty() {
        let fix = grey
            .iter()
            .map(|c| {
                request(
                    "PATCH",
                    &collection_path(c),
                    Some(&obj("optimizers_config", J::Obj(vec![]))),
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        out.push(
            HealthCheck::new(
                "collections_grey",
                PERFORMANCE,
                format!("{} colecciones en gris: optimizaciones pendientes sin empezar", grey.len()),
                Severity::Warning,
            )
            .detail("Suele pasar después de reiniciar el servidor en medio de una optimización: quedan segmentos sin optimizar, que buscan más lento, hasta que llegue una actualización. Un PATCH vacío del optimizador las arranca.")
            .objects(grey)
            .fix(fix),
        );
    }
    if !yellow.is_empty() {
        out.push(
            HealthCheck::new(
                "collections_yellow",
                PERFORMANCE,
                format!("{} colecciones optimizándose (amarillo)", yellow.len()),
                Severity::Info,
            )
            .detail("Qdrant está uniendo segmentos o armando índices. Mientras tanto las búsquedas funcionan, pero pueden ser más lentas; se ve en Monitor › Procesos.")
            .objects(yellow),
        );
    }
    if collections
        .iter()
        .all(|(_, i)| i.get("status").and_then(J::as_str) == Some("green"))
        && !collections.is_empty()
    {
        out.push(HealthCheck::new(
            "collections_status",
            CONFIG,
            "Todas las colecciones están en verde",
            Severity::Ok,
        ));
    }
    let errors: Vec<String> = collections
        .iter()
        .filter_map(|(n, i)| {
            let e = i.at(&["optimizer_status", "error"])?;
            Some(format!("{n}: {}", e.text()))
        })
        .collect();
    if !errors.is_empty() {
        out.push(
            HealthCheck::new(
                "optimizer_error",
                CONFIG,
                format!("El optimizador falló en {} colecciones", errors.len()),
                Severity::Critical,
            )
            .detail("Mientras el optimizador tenga un error, la colección no une segmentos ni arma índices. Corregí la causa (disco lleno, memoria) y reiniciá el servidor o mandá una actualización a la colección.")
            .objects(errors),
        );
    }
    let warnings: Vec<String> = collections
        .iter()
        .flat_map(|(n, i)| {
            i.get("warnings")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(|w| w.get("message").map(|m| format!("{n}: {}", m.text())))
                .collect::<Vec<_>>()
        })
        .collect();
    if !warnings.is_empty() {
        out.push(
            HealthCheck::new(
                "collection_warnings",
                CONFIG,
                format!("Qdrant advierte sobre {} colecciones", warnings.len()),
                Severity::Warning,
            )
            .detail("Advertencias que Qdrant da en la información de cada colección, con su texto.")
            .objects(warnings),
        );
    }
}

/// Indexing (`indexing_threshold` 0) or the optimizer
/// (`max_optimization_threads` 0) turned off.
fn switched_off(out: &mut Vec<HealthCheck>, collections: &[(String, J)]) {
    let zero = |i: &J, key: &str| config::optimizer(i, key).and_then(J::as_u64) == Some(0);
    let indexing: Vec<&String> = collections
        .iter()
        .filter(|(_, i)| zero(i, "indexing_threshold") && config::points(i) >= BIG)
        .map(|(n, _)| n)
        .collect();
    if !indexing.is_empty() {
        let mut fix = String::from("# 10000 KB es el umbral que Qdrant usa por omisión.");
        for c in &indexing {
            fix.push_str("\n\n");
            fix.push_str(&request(
                "PATCH",
                &collection_path(c),
                Some(&obj(
                    "optimizers_config",
                    obj("indexing_threshold", J::Num(10_000.into())),
                )),
            ));
        }
        out.push(
            HealthCheck::new(
                "indexing_off",
                PERFORMANCE,
                format!("Sin índice de vectores en {} colecciones grandes", indexing.len()),
                Severity::Warning,
            )
            .detail("Con indexing_threshold en 0 Qdrant no arma el índice HNSW y cada búsqueda compara la consulta con todos los vectores. Se apaga para cargas masivas; al terminar, hay que volver a prenderlo.")
            .objects(indexing.into_iter().cloned().collect())
            .fix(fix),
        );
    }
    let optimizer: Vec<&String> = collections
        .iter()
        .filter(|(_, i)| zero(i, "max_optimization_threads"))
        .map(|(n, _)| n)
        .collect();
    if !optimizer.is_empty() {
        let fix = optimizer
            .iter()
            .map(|c| {
                request(
                    "PATCH",
                    &collection_path(c),
                    Some(&obj(
                        "optimizers_config",
                        obj("max_optimization_threads", J::Str("auto".into())),
                    )),
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        out.push(
            HealthCheck::new(
                "optimizer_off",
                PERFORMANCE,
                format!("Optimizador apagado en {} colecciones", optimizer.len()),
                Severity::Warning,
            )
            .detail("Con max_optimization_threads en 0 Qdrant no une segmentos, no limpia los puntos borrados ni arma índices: las búsquedas se vuelven más lentas con cada escritura. Se apaga para cargas masivas; al terminar, hay que volver a prenderlo.")
            .objects(optimizer.into_iter().cloned().collect())
            .fix(fix),
        );
    }
}

/// The payload index that suits a sampled value; `None` for nested objects.
fn index_for(v: &J) -> Option<&'static str> {
    match v {
        J::Bool(_) => Some("bool"),
        J::Num(n) if n.is_f64() => Some("float"),
        J::Num(_) => Some("integer"),
        J::Str(s) => Some(if is_uuid(s) {
            "uuid"
        } else if chrono::DateTime::parse_from_rfc3339(s).is_ok() {
            "datetime"
        } else if s.chars().count() > 50 && s.contains(' ') {
            "text"
        } else {
            "keyword"
        }),
        J::Arr(items) => items
            .iter()
            .find(|x| !matches!(x, J::Null))
            .and_then(index_for),
        J::Obj(_) if v.get("lat").is_some() && v.get("lon").is_some() => Some("geo"),
        _ => None,
    }
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Payload fields of big collections without an index, and indexes on a
/// field no point has.
fn payload_indexes(
    out: &mut Vec<HealthCheck>,
    collections: &[(String, J)],
    samples: &[(String, Vec<J>)],
) {
    let mut missing: Vec<(String, String, &'static str)> = Vec::new();
    for (name, points) in samples {
        let Some((_, info)) = collections.iter().find(|(n, _)| n == name) else {
            continue;
        };
        if config::points(info) < BIG {
            continue;
        }
        let indexed = |f: &str| info.at(&["payload_schema", f]).is_some();
        for p in points {
            let Some(J::Obj(payload)) = p.get("payload") else {
                continue;
            };
            for (field, value) in payload {
                if indexed(field) || missing.iter().any(|(c, f, _)| c == name && f == field) {
                    continue;
                }
                if let Some(schema) = index_for(value) {
                    missing.push((name.clone(), field.clone(), schema));
                }
            }
        }
    }
    if !missing.is_empty() {
        let mut fix = String::from(
            "# Creá solo los índices de los campos por los que filtrás: cada uno ocupa memoria.",
        );
        for (c, f, schema) in &missing {
            let body = J::Obj(vec![
                ("field_name".into(), J::Str(f.clone())),
                ("field_schema".into(), J::Str(schema.to_string())),
            ]);
            fix.push_str("\n\n");
            fix.push_str(&request(
                "PUT",
                &format!("{}/index?wait=true", collection_path(c)),
                Some(&body),
            ));
        }
        out.push(
            HealthCheck::new(
                "unindexed_fields",
                PERFORMANCE,
                format!("{} campos del payload sin índice en colecciones grandes", missing.len()),
                Severity::Info,
            )
            .detail("Si filtrás, agrupás o facetás por estos campos, un índice de payload acelera esas búsquedas y ayuda a Qdrant a elegir entre el índice HNSW y el filtro. Si no los usás en filtros, no hace falta. El tipo propuesto sale de los valores de una muestra de puntos.")
            .objects(missing.iter().map(|(c, f, _)| format!("{c}.{f}")).collect())
            .fix(fix),
        );
    }
    let mut empty: Vec<(String, String)> = Vec::new();
    for (name, info) in collections {
        if config::points(info) == 0 {
            continue;
        }
        if let Some(J::Obj(schema)) = info.get("payload_schema") {
            for (field, idx) in schema {
                if idx.get("points").and_then(J::as_u64) == Some(0) {
                    empty.push((name.clone(), field.clone()));
                }
            }
        }
    }
    if !empty.is_empty() {
        let mut fix = String::from(
            "# Si el campo está mal escrito, borrá el índice y crealo con el nombre de los puntos.",
        );
        for (c, f) in &empty {
            fix.push_str(&format!(
                "\n\nDELETE {}/index/{}?wait=true",
                collection_path(c),
                crate::collection::seg(f)
            ));
        }
        out.push(
            HealthCheck::new(
                "empty_indexes",
                SPACE,
                format!("{} índices de payload sobre campos que ningún punto tiene", empty.len()),
                Severity::Info,
            )
            .detail("Ningún punto de la colección tiene estos campos: el índice no acelera nada. Puede ser un nombre mal escrito o un campo que todavía no llegó.")
            .objects(empty.iter().map(|(c, f)| format!("{c}.{f}")).collect())
            .fix(fix),
        );
    }
}

fn gib(bytes: f64) -> String {
    format!("{:.1} GiB", bytes / (1024.0 * 1024.0 * 1024.0))
}

/// Raw vectors in memory: without quantization, and all of them against
/// the machine's memory.
fn vector_memory(out: &mut Vec<HealthCheck>, f: &Facts) {
    // (collection, vector, bytes in memory, quantized)
    let mut in_ram: Vec<(String, String, f64, bool)> = Vec::new();
    for (name, info) in f.collections {
        let points = config::points(info) as f64;
        for (vector, v) in config::dense(info) {
            let on_disk = v.get("on_disk").and_then(J::as_bool) == Some(true);
            let multi = v
                .get("multivector_config")
                .is_some_and(|m| !matches!(m, J::Null));
            let Some(dims) = v.get("size").and_then(J::as_u64) else {
                continue;
            };
            if on_disk || multi {
                continue;
            }
            let bytes = points * dims as f64 * config::element_bytes(v);
            in_ram.push((
                name.clone(),
                vector,
                bytes,
                config::quantization(info, v).is_some(),
            ));
        }
    }
    let mut unquantized: Vec<(String, f64)> = Vec::new();
    for (c, _, bytes, quantized) in &in_ram {
        if *quantized {
            continue;
        }
        match unquantized.iter_mut().find(|(n, _)| n == c) {
            Some((_, b)) => *b += bytes,
            None => unquantized.push((c.clone(), *bytes)),
        }
    }
    unquantized.retain(|(_, b)| *b >= QUANTIZE_FROM);
    if !unquantized.is_empty() {
        let mut fix = String::from("# Cuantización escalar: una copia int8 de los vectores, 4 veces más chica, siempre en memoria; Qdrant busca con ella y corrige el orden con los originales.");
        for (c, _) in &unquantized {
            let scalar = J::Obj(vec![
                ("type".into(), J::Str("int8".into())),
                (
                    "quantile".into(),
                    J::Num(serde_json::Number::from_f64(0.99).expect("finite")),
                ),
                ("always_ram".into(), J::Bool(true)),
            ]);
            fix.push_str("\n\n");
            fix.push_str(&request(
                "PATCH",
                &collection_path(c),
                Some(&obj("quantization_config", obj("scalar", scalar))),
            ));
        }
        out.push(
            HealthCheck::new(
                "quantization",
                MEMORY,
                format!("{} colecciones con más de 1 GiB de vectores sin cuantizar en memoria", unquantized.len()),
                Severity::Info,
            )
            .detail("Cuantizar los vectores reduce la memoria que necesitan las búsquedas a la cuarta parte (escalar) o más (binaria), con una pérdida de precisión chica que el rescore compensa. Qdrant la aplica en la próxima optimización.")
            .objects(unquantized.iter().map(|(c, b)| format!("{c} ({})", gib(*b))).collect())
            .fix(fix),
        );
    }
    let ram = f
        .telemetry
        .and_then(|t| t.at(&["app", "system", "ram_size"]))
        .and_then(J::as_u64)
        .map(|k| k as f64 * 1024.0)
        .filter(|r| *r > 0.0);
    let (Some(ram), false) = (ram, in_ram.is_empty()) else {
        return;
    };
    let used: f64 = in_ram.iter().map(|(_, _, b, _)| b).sum();
    let share = used / ram;
    let severity = if share >= 0.9 {
        Severity::Critical
    } else if share >= 0.5 {
        Severity::Warning
    } else {
        Severity::Ok
    };
    let mut check = HealthCheck::new(
        "vectors_memory",
        MEMORY,
        format!("Los vectores en memoria ocupan unos {} de {} ({:.0} %)", gib(used), gib(ram), share * 100.0),
        severity,
    )
    .detail("Sin on_disk, Qdrant guarda los vectores originales en memoria. Si no entran, el sistema empieza a paginar y las búsquedas se vuelven lentas, o el proceso se queda sin memoria. Guardarlos en disco (on_disk) con la cuantización en memoria mantiene las búsquedas rápidas.");
    if severity != Severity::Ok {
        let mut by_collection: Vec<(String, Vec<String>, f64)> = Vec::new();
        for (c, v, b, _) in &in_ram {
            match by_collection.iter_mut().find(|(n, _, _)| n == c) {
                Some((_, vs, total)) => {
                    vs.push(v.clone());
                    *total += b;
                }
                None => by_collection.push((c.clone(), vec![v.clone()], *b)),
            }
        }
        by_collection.sort_by(|a, b| b.2.total_cmp(&a.2));
        let mut fix = String::from("# Con los vectores en disco, la cuantización (always_ram) mantiene las búsquedas rápidas. Qdrant los mueve en la próxima optimización.");
        for (c, vectors, _) in &by_collection {
            let body = obj(
                "vectors",
                J::Obj(
                    vectors
                        .iter()
                        .map(|v| (v.clone(), obj("on_disk", J::Bool(true))))
                        .collect(),
                ),
            );
            fix.push_str("\n\n");
            fix.push_str(&request("PATCH", &collection_path(c), Some(&body)));
        }
        check = check
            .objects(
                by_collection
                    .iter()
                    .map(|(c, _, b)| format!("{c} ({})", gib(*b)))
                    .collect(),
            )
            .fix(fix);
    }
    out.push(check);
}

/// The server asks for a key, and it doesn't travel in plain text.
fn key(out: &mut Vec<HealthCheck>, credential: &Credential, base: &str) {
    let host = base
        .split("://")
        .nth(1)
        .unwrap_or(base)
        .split(['/', ':'])
        .next()
        .unwrap_or_default();
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[") || host.starts_with("127.");
    let plain = base.starts_with("http://");
    out.push(match credential {
        Credential::None => HealthCheck::new(
            "api_key",
            SECURITY,
            "El servidor no pide clave de API",
            Severity::Warning,
        )
        .detail("Cualquiera que llegue al puerto puede leer, cambiar o borrar colecciones. Configurá service.api_key (y service.read_only_api_key para quien solo consulta) y usá TLS."),
        _ if plain && !loopback => HealthCheck::new(
            "api_key",
            SECURITY,
            "La clave de API viaja sin cifrar (HTTP)",
            Severity::Warning,
        )
        .detail("La conexión usa http: la clave va en texto plano y cualquiera en la red puede copiarla. Activá TLS en Qdrant (service.enable_tls) o poné un proxy con HTTPS delante."),
        _ => HealthCheck::new("api_key", SECURITY, "El servidor pide clave de API", Severity::Ok),
    });
}

/// Quotas over their limit: the server refuses writes.
fn quotas(out: &mut Vec<HealthCheck>, telemetry: Option<&J>) {
    let exceeded = |k: &str| {
        telemetry
            .and_then(|t| t.at(&["quota", "exceeded", k]))
            .and_then(J::as_bool)
            == Some(true)
    };
    if exceeded("resident_memory") {
        out.push(
            HealthCheck::new(
                "quota_memory",
                MEMORY,
                "El servidor rechaza escrituras: pasó el límite de memoria",
                Severity::Critical,
            )
            .detail("La memoria del proceso llegó a max_resident_memory_percent de las cuotas: Qdrant rechaza las escrituras que consumen memoria hasta bajar del límite. Liberá memoria (vectores en disco, cuantización, borrar colecciones) o subí el límite en Propiedades."),
        );
    }
    if exceeded("disk_usage") {
        out.push(
            HealthCheck::new(
                "quota_disk",
                SPACE,
                "El servidor rechaza escrituras: pasó el límite de disco",
                Severity::Critical,
            )
            .detail("El disco llegó a max_disk_usage_percent de las cuotas: Qdrant rechaza las escrituras que ocupan disco. Liberá espacio (snapshots viejos, colecciones que no se usan) o subí el límite en Propiedades."),
        );
    }
}

/// Dead replicas and collections with one copy, in a cluster.
fn cluster(out: &mut Vec<HealthCheck>, f: &Facts) {
    let clustered = f
        .telemetry
        .and_then(|t| t.at(&["cluster", "enabled"]))
        .and_then(J::as_bool)
        == Some(true);
    if !clustered {
        return;
    }
    let mut dead = Vec::new();
    for (c, info) in f.clusters {
        let me = info.get("peer_id").map(J::text).unwrap_or_default();
        for (list, local) in [("local_shards", true), ("remote_shards", false)] {
            for s in info.get(list).and_then(J::as_arr).unwrap_or_default() {
                if s.get("state").and_then(J::as_str) != Some("Dead") {
                    continue;
                }
                let shard = s.get("shard_id").map(J::text).unwrap_or_default();
                dead.push(if local {
                    format!("{c}: shard {shard} en este nodo ({me})")
                } else {
                    format!(
                        "{c}: shard {shard} en el nodo {}",
                        s.get("peer_id").map(J::text).unwrap_or_default()
                    )
                });
            }
        }
    }
    if !dead.is_empty() {
        out.push(
            HealthCheck::new(
                "dead_replicas",
                REPLICATION,
                format!("{} réplicas de shards muertas", dead.len()),
                Severity::Critical,
            )
            .detail("Una réplica muerta no recibe lecturas ni escrituras. Qdrant la recupera desde otra réplica cuando su nodo vuelve; si el nodo no vuelve, hay que replicar el shard en otro (POST /collections/<colección>/cluster con replicate_shard) y sacar el nodo.")
            .objects(dead),
        );
    }
    let peers = f
        .telemetry
        .and_then(|t| t.at(&["cluster", "status", "number_of_peers"]))
        .and_then(J::as_u64)
        .unwrap_or(0);
    let single: Vec<String> = f
        .collections
        .iter()
        .filter(|(_, i)| {
            i.at(&["config", "params", "replication_factor"])
                .and_then(J::as_u64)
                == Some(1)
        })
        .map(|(n, _)| n.clone())
        .collect();
    if peers > 1 && !single.is_empty() {
        out.push(
            HealthCheck::new(
                "replication_factor",
                REPLICATION,
                format!("{} colecciones sin réplicas en un cluster de {peers} nodos", single.len()),
                Severity::Info,
            )
            .detail("Con replication_factor 1, si se cae el nodo de un shard sus puntos no se pueden leer ni escribir hasta que vuelva. Subir replication_factor vale para los shards nuevos; los que ya existen se replican con replicate_shard.")
            .objects(single),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn info(status: &str, points: u64, extra_config: &str) -> J {
        j(&format!(
            r#"{{"status":"{status}","optimizer_status":"ok","points_count":{points},"indexed_vectors_count":0,
               "config":{{"params":{{"vectors":{{"size":4,"distance":"Cosine"}},"replication_factor":1}},
                 "hnsw_config":{{"m":16}},"optimizer_config":{{"indexing_threshold":10000,"max_optimization_threads":null}}{extra_config}}},
               "payload_schema":{{"city":{{"data_type":"keyword","points":{points}}}}}}}"#
        ))
    }

    fn facts<'a>(
        collections: &'a [(String, J)],
        samples: &'a [(String, Vec<J>)],
        telemetry: Option<&'a J>,
        credential: &'a Credential,
    ) -> Facts<'a> {
        Facts {
            issues: None,
            collections,
            samples,
            telemetry,
            clusters: &[],
            credential,
            base: "http://127.0.0.1:6333",
            total_collections: collections.len(),
        }
    }

    fn find<'a>(c: &'a [HealthCheck], id: &str) -> &'a HealthCheck {
        c.iter()
            .find(|x| x.id == id)
            .unwrap_or_else(|| panic!("no {id}: {:?}", c.iter().map(|x| &x.id).collect::<Vec<_>>()))
    }

    #[test]
    fn what_qdrant_reports_with_its_fix() {
        let issues = j(r#"{"issues":[
          {"id":"UNINDEXED_FIELD/demo/city","description":"Unindexed field 'city' might be slowing queries down in collection 'demo'",
           "solution":{"immediate":{"message":"Create an index","action":{"method":"PUT","uri":"/collections/demo/index","headers":{"content-type":"application/json"},"body":{"field_name":"city","field_schema":"keyword"}}}},
           "timestamp":"2026-11-28T21:00:00Z","related_collection":"demo"},
          {"id":"UNINDEXED_FIELD/demo/n","description":"Unindexed field 'n'",
           "solution":{"immediate_choice":[
             {"message":"a","action":{"method":"PUT","uri":"/collections/demo/index","headers":{},"body":{"field_name":"n","field_schema":"integer"}}},
             {"message":"b","action":{"method":"PUT","uri":"/collections/demo/index","headers":{},"body":{"field_name":"n","field_schema":"float"}}}]},
           "related_collection":"demo"},
          {"id":"TOO_MANY_COLLECTIONS","description":"Too many collections","solution":{"refactor":"Use multitenancy"}},
          {"id":"WEIRD/x","description":"Something","solution":{"immediate":{"message":"m","action":{"method":"PUT","uri":"evil\nPOST /x","headers":{},"body":null}}}}
        ]}"#);
        let cred = Credential::Key;
        let c = checks(&Facts {
            issues: Some(&issues),
            ..facts(&[], &[], None, &cred)
        });
        let u = find(&c, "issue:UNINDEXED_FIELD/demo/city");
        assert_eq!(
            (u.category.as_str(), u.severity),
            (PERFORMANCE, Severity::Warning)
        );
        assert!(
            u.title.contains("«city»") && u.title.contains("«demo»"),
            "{}",
            u.title
        );
        assert_eq!(u.objects, ["demo"]);
        assert_eq!(
            u.fix.as_deref(),
            Some("PUT /collections/demo/index?wait=true\n{\n  \"field_name\": \"city\",\n  \"field_schema\": \"keyword\"\n}")
        );
        // Several solutions: the first one, the rest as comments to pick from.
        let n = find(&c, "issue:UNINDEXED_FIELD/demo/n")
            .fix
            .clone()
            .unwrap();
        assert!(
            n.starts_with("PUT /collections/demo/index?wait=true\n{"),
            "{n}"
        );
        assert!(
            n.contains("# O bien:\n# PUT /collections/demo/index?wait=true\n# {"),
            "{n}"
        );
        assert!(n.contains("# \"field_schema\": \"float\""), "{n}");
        let t = find(&c, "issue:TOO_MANY_COLLECTIONS");
        assert_eq!(t.category, CONFIG);
        assert!(t.detail.contains("Use multitenancy") && t.fix.is_none());
        // A request Qdrant proposes that isn't a plain path is not offered.
        let w = find(&c, "issue:WEIRD/x");
        assert!(w.fix.is_none() && w.title == "Something");

        let none = j(r#"{"issues":[]}"#);
        let c = checks(&Facts {
            issues: Some(&none),
            ..facts(&[], &[], None, &cred)
        });
        assert_eq!(find(&c, "issues").severity, Severity::Ok);
    }

    #[test]
    fn statuses_errors_and_warnings() {
        let cols = vec![
            ("ok".to_string(), info("green", 5, "")),
            ("paused".to_string(), info("grey", 5, "")),
            ("busy".to_string(), info("yellow", 5, "")),
            (
                "bad".to_string(),
                j(
                    r#"{"status":"red","optimizer_status":{"error":"No space left on device"},"points_count":1,"warnings":[{"message":"Shard 0 is dead"}],"config":{}}"#,
                ),
            ),
        ];
        let cred = Credential::Key;
        let c = checks(&facts(&cols, &[], None, &cred));
        let red = find(&c, "collections_red");
        assert_eq!(
            (red.severity, red.objects.clone()),
            (Severity::Critical, vec!["bad".to_string()])
        );
        let grey = find(&c, "collections_grey");
        assert_eq!(grey.severity, Severity::Warning);
        assert_eq!(
            grey.fix.as_deref(),
            Some("PATCH /collections/paused\n{\n  \"optimizers_config\": {}\n}")
        );
        assert_eq!(find(&c, "collections_yellow").severity, Severity::Info);
        let e = find(&c, "optimizer_error");
        assert_eq!(e.severity, Severity::Critical);
        assert_eq!(e.objects, ["bad: No space left on device"]);
        assert_eq!(
            find(&c, "collection_warnings").objects,
            ["bad: Shard 0 is dead"]
        );
        // All green.
        let cols = vec![("ok".to_string(), info("green", 5, ""))];
        let c = checks(&facts(&cols, &[], None, &cred));
        assert_eq!(find(&c, "collections_status").severity, Severity::Ok);
    }

    #[test]
    fn indexing_and_the_optimizer_off() {
        let off = info("green", BIG, "").to_string_for_test();
        let off = off
            .replace("\"indexing_threshold\":10000", "\"indexing_threshold\":0")
            .replace(
                "\"max_optimization_threads\":null",
                "\"max_optimization_threads\":0",
            );
        let cols = vec![
            ("bulk".to_string(), j(&off)),
            (
                "small".to_string(),
                j(&off.replace(&format!("\"points_count\":{BIG}"), "\"points_count\":3")),
            ),
        ];
        let cred = Credential::Key;
        let c = checks(&facts(&cols, &[], None, &cred));
        let i = find(&c, "indexing_off");
        assert_eq!(i.objects, ["bulk"]);
        assert_eq!(
            i.fix
                .as_deref()
                .unwrap()
                .lines()
                .find(|l| !l.starts_with('#') && !l.is_empty()),
            Some("PATCH /collections/bulk")
        );
        assert!(i
            .fix
            .as_deref()
            .unwrap()
            .contains("\"indexing_threshold\": 10000"));
        let o = find(&c, "optimizer_off");
        assert_eq!(o.objects, ["bulk", "small"]);
        assert!(o
            .fix
            .as_deref()
            .unwrap()
            .contains("\"max_optimization_threads\": \"auto\""));
    }

    #[test]
    fn payload_fields_without_an_index_and_indexes_without_points() {
        let big = info("green", BIG, "");
        let empty = j(&big
            .to_string_for_test()
            .replace("\"points\":10000", "\"points\":0"));
        let cols = vec![("big".to_string(), big), ("empty".to_string(), empty)];
        let samples = vec![(
            "big".to_string(),
            vec![
                j(
                    r#"{"id":1,"payload":{"city":"a","price":3.5,"n":1,"ok":true,"at":"2026-11-28T10:00:00Z","uid":"5c56c793-69f3-4fbf-87e6-c4bf54c28c26","tags":["x"],"loc":{"lat":1.0,"lon":2.0},"meta":{"a":1},"bio":"una frase larga con muchas palabras que no sirve como palabra clave para filtrar nada"}}"#,
                ),
                j(r#"{"id":2,"payload":{"n":2}}"#),
            ],
        )];
        let cred = Credential::Key;
        let c = checks(&facts(&cols, &samples, None, &cred));
        let u = find(&c, "unindexed_fields");
        assert_eq!(u.severity, Severity::Info);
        assert_eq!(
            u.objects,
            [
                "big.price",
                "big.n",
                "big.ok",
                "big.at",
                "big.uid",
                "big.tags",
                "big.loc",
                "big.bio"
            ]
        );
        let fix = u.fix.clone().unwrap();
        for (field, schema) in [
            ("price", "\"float\""),
            ("n", "\"integer\""),
            ("ok", "\"bool\""),
            ("at", "\"datetime\""),
            ("uid", "\"uuid\""),
            ("tags", "\"keyword\""),
            ("loc", "\"geo\""),
            ("bio", "\"text\""),
        ] {
            assert!(
                fix.contains(&format!(
                    "\"field_name\": \"{field}\",\n  \"field_schema\": {schema}"
                )),
                "{field}: {fix}"
            );
        }
        assert!(fix.starts_with("# "), "{fix}");
        let e = find(&c, "empty_indexes");
        assert_eq!(e.objects, ["empty.city"]);
        assert_eq!(
            e.fix.as_deref().unwrap().lines().last(),
            Some("DELETE /collections/empty/index/city?wait=true")
        );
    }

    #[test]
    fn vectors_in_memory() {
        // 2^20 points × 512 floats = 2 GiB in memory, no quantization.
        let big = j(
            r#"{"status":"green","points_count":1048576,"config":{"params":{"vectors":{"size":512,"distance":"Cosine"}},"optimizer_config":{"indexing_threshold":10000}},"payload_schema":{}}"#,
        );
        let disk = j(
            r#"{"status":"green","points_count":1048576,"config":{"params":{"vectors":{"img":{"size":512,"distance":"Dot","on_disk":true}}},"optimizer_config":{"indexing_threshold":10000}},"payload_schema":{}}"#,
        );
        let quantized = j(
            r#"{"status":"green","points_count":1048576,"config":{"params":{"vectors":{"size":512,"distance":"Dot"}},"quantization_config":{"scalar":{"type":"int8"}},"optimizer_config":{"indexing_threshold":10000}},"payload_schema":{}}"#,
        );
        let cols = vec![
            ("big".to_string(), big),
            ("disk".to_string(), disk),
            ("q".to_string(), quantized),
        ];
        // 4 GiB of RAM (in KiB).
        let t = j(r#"{"app":{"system":{"ram_size":4194304}},"cluster":{"enabled":false}}"#);
        let cred = Credential::Key;
        let c = checks(&facts(&cols, &[], Some(&t), &cred));
        let q = find(&c, "quantization");
        assert_eq!(q.objects, ["big (2.0 GiB)"]);
        assert!(q.fix.as_deref().unwrap().contains(
            "PATCH /collections/big\n{\n  \"quantization_config\": {\n    \"scalar\": {"
        ));
        // 4 GiB of vectors in memory (big and q) on a 4 GiB machine.
        let m = find(&c, "vectors_memory");
        assert_eq!(m.severity, Severity::Critical);
        let fix = m.fix.clone().unwrap();
        assert!(
            fix.contains(
                "PATCH /collections/big\n{\n  \"vectors\": {\n    \"\": {\n      \"on_disk\": true"
            ),
            "{fix}"
        );
        assert!(!fix.contains("/collections/disk"), "{fix}");
        // Plenty of memory.
        let t = j(r#"{"app":{"system":{"ram_size":67108864}}}"#);
        let c = checks(&facts(&cols, &[], Some(&t), &cred));
        assert_eq!(find(&c, "vectors_memory").severity, Severity::Ok);
    }

    #[test]
    fn the_key_quotas_and_the_cluster() {
        let c = checks(&facts(&[], &[], None, &Credential::None));
        assert_eq!(find(&c, "api_key").severity, Severity::Warning);
        let c = checks(&Facts {
            base: "http://qdrant.example.com:6333",
            ..facts(&[], &[], None, &Credential::Key)
        });
        assert_eq!(find(&c, "api_key").severity, Severity::Warning);
        assert!(find(&c, "api_key").title.contains("HTTP"));
        let c = checks(&Facts {
            base: "https://x.cloud.qdrant.io:6333",
            ..facts(&[], &[], None, &Credential::Key)
        });
        assert_eq!(find(&c, "api_key").severity, Severity::Ok);

        let t = j(
            r#"{"quota":{"config":{"enabled":true},"exceeded":{"resident_memory":true,"disk_usage":false}},
                      "cluster":{"enabled":true,"status":{"number_of_peers":3}}}"#,
        );
        let cols = vec![("one".to_string(), info("green", 5, ""))];
        let clusters = vec![(
            "one".to_string(),
            j(
                r#"{"peer_id":1,"local_shards":[{"shard_id":0,"state":"Active"}],"remote_shards":[{"shard_id":0,"peer_id":2,"state":"Dead"}]}"#,
            ),
        )];
        let cred = Credential::Key;
        let c = checks(&Facts {
            clusters: &clusters,
            ..facts(&cols, &[], Some(&t), &cred)
        });
        let q = find(&c, "quota_memory");
        assert_eq!(q.severity, Severity::Critical);
        assert!(!c.iter().any(|x| x.id == "quota_disk"));
        let d = find(&c, "dead_replicas");
        assert_eq!(
            (d.severity, d.objects.clone()),
            (
                Severity::Critical,
                vec!["one: shard 0 en el nodo 2".to_string()]
            )
        );
        assert_eq!(find(&c, "replication_factor").objects, ["one"]);
    }

    #[test]
    fn a_partial_look_says_so() {
        let cols = vec![("a".to_string(), info("green", 5, ""))];
        let cred = Credential::Key;
        let c = checks(&Facts {
            total_collections: 900,
            ..facts(&cols, &[], None, &cred)
        });
        assert!(find(&c, "collections_partial").title.contains("1 de 900"));
    }

    trait ForTest {
        fn to_string_for_test(&self) -> String;
    }
    impl ForTest for J {
        fn to_string_for_test(&self) -> String {
            self.compact()
        }
    }
}
