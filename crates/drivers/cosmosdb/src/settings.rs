//! "Comparar configuración" (docs/config-compare.md) on Azure Cosmos DB for
//! NoSQL. What the data plane (the account key) reads:
//!
//! - **Account** (`GET /`): the consistency policy, the regions it writes
//!   and reads in, multi-region writes, the replication and read policies
//!   and the query engine's limits (`queryEngineConfiguration`). All of
//!   them read-only here: Azure (portal, CLI, ARM) changes them. The
//!   version is the gateway's (`x-ms-gatewayversion`).
//! - **Database:** its shared throughput (its offer), manual or autoscale.
//! - **Containers** (named `<container>/<setting>`): the indexing policy,
//!   default and analytical TTL, computed properties, geospatial type, full
//!   text and change feed policies, its own throughput; and, read-only
//!   because they're fixed at creation, the partition key, unique keys,
//!   conflict resolution and vector embeddings. Settings made of several
//!   values are JSON in the REST API's names, so the script takes them
//!   whole.
//! - **Script:** `ALTER DATABASE` / `ALTER CONTAINER` (the driver's
//!   statements, see `ddl`).
//!
//! What only Azure Resource Manager has (capacity mode, backups, network,
//! keys…) isn't readable with the account key: a note says so.

use crate::ddl::{q, AUTOSCALE_KEY, MANUAL_KEY};
use crate::{enc, CosmosSession, API_VERSION};
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use reqwest::Method;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

const INDEXING: &str = "indexingPolicy";
const TTL: &str = "defaultTtl";
const ANALYTICAL_TTL: &str = "analyticalStorageTtl";
const COMPUTED: &str = "computedProperties";
const GEOSPATIAL: &str = "geospatialConfig";
const FULL_TEXT: &str = "fullTextPolicy";
const CHANGE_FEED: &str = "changeFeedPolicy";
/// Fixed when the container is created.
const FIXED: &[&str] = &[
    "partitionKey",
    "uniqueKeyPolicy",
    "conflictResolutionPolicy",
    "vectorEmbeddingPolicy",
];
const RU: &str = "RU/s";
const DATABASE: &str = "Base de datos";
const AZURE: &str = "Se cambia en Azure (portal, CLI o ARM), no con la clave de la cuenta.";

/// Only a lost connection (or a refused key) stops the read.
fn fatal(e: &Error) -> bool {
    e.is_connect() || matches!(e, Error::AuthFailed(_))
}

/// A JSON value as the setting's text: strings bare, the rest compact
/// JSON (objects with their keys sorted).
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "real",
        Value::Number(_) => "integer",
        Value::Array(_) => "list",
        _ => "string",
    }
}

fn account_category(name: &str) -> &'static str {
    if name.starts_with("userConsistencyPolicy") {
        "Consistencia"
    } else if name.starts_with("queryEngineConfiguration") {
        "Consultas"
    } else if name.contains("ReplicationPolicy") || name.starts_with("readPolicy") {
        "Replicación"
    } else if name.contains("Locations") || name.contains("Region") {
        "Regiones"
    } else {
        "Cuenta"
    }
}

/// The account's settings from `GET /`.
fn account(a: &Value) -> Vec<Setting> {
    let mut out = Vec::new();
    let Some(o) = a.as_object() else {
        return out;
    };
    let mut push = |name: String, v: &Value| {
        let default = match name.as_str() {
            "userConsistencyPolicy.defaultConsistencyLevel" => Some("Session"),
            "enableMultipleWriteLocations" => Some("false"),
            _ => None,
        };
        let kind = if default == Some("Session") {
            "enum"
        } else {
            kind_of(v)
        };
        out.push(Setting {
            category: Some(account_category(&name).into()),
            kind: Some(kind.into()),
            unit: name.ends_with("InSeconds").then(|| "s".into()),
            default: default.map(str::to_string),
            description: Some(AZURE.into()),
            read_only: true,
            ..Setting::server(name, Some(text(v)))
        });
    };
    for (k, v) in o {
        match (k.as_str(), v) {
            // Links and the system properties.
            (k, _) if k.starts_with('_') || matches!(k, "id" | "media" | "addresses") => {}
            ("writableLocations" | "readableLocations", Value::Array(l)) => {
                let names: Vec<String> = l
                    .iter()
                    .filter_map(|r| r.get("name")?.as_str().map(str::to_string))
                    .collect();
                push(k.to_string(), &json!(names));
            }
            // A JSON object in a string.
            ("queryEngineConfiguration", Value::String(s)) => {
                if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(s) {
                    for (n, v) in &m {
                        push(format!("{k}.{n}"), v);
                    }
                }
            }
            (_, Value::Object(m)) => {
                for (n, v) in m {
                    push(format!("{k}.{n}"), v);
                }
            }
            (_, v) => push(k.to_string(), v),
        }
    }
    if let Some(id) = o.get("id").and_then(Value::as_str) {
        out.push(Setting {
            category: Some("Cuenta".into()),
            kind: Some("string".into()),
            description: Some("El nombre de la cuenta.".into()),
            read_only: true,
            host_specific: true,
            ..Setting::server("id", Some(id.to_string()))
        });
    }
    out
}

/// An offer's manual RU/s and autoscale maximum.
fn throughput(offer: Option<&Value>) -> (Option<u64>, Option<u64>) {
    let Some(o) = offer else {
        return (None, None);
    };
    match o
        .pointer("/content/offerAutopilotSettings/maxThroughput")
        .and_then(Value::as_u64)
    {
        Some(max) => (None, Some(max)),
        None => (
            o.pointer("/content/offerThroughput")
                .and_then(Value::as_u64),
            None,
        ),
    }
}

/// One setting of a database or a container, before it's a [`Setting`].
struct Row {
    name: &'static str,
    value: Option<String>,
    kind: &'static str,
    unit: Option<&'static str>,
    default: Option<&'static str>,
    read_only: bool,
    description: Option<&'static str>,
}

fn row(name: &'static str, value: Option<String>, kind: &'static str) -> Row {
    Row {
        name,
        value,
        kind,
        unit: None,
        default: None,
        read_only: false,
        description: None,
    }
}

/// Both throughputs, always there (`None` when not in use), so a change of
/// mode can take its RU/s along.
fn throughput_rows(offer: Option<&Value>) -> [Row; 2] {
    let (manual, max) = throughput(offer);
    [
        Row {
            unit: Some(RU),
            description: Some("RU/s fijas (manual)."),
            ..row(MANUAL_KEY, manual.map(|n| n.to_string()), "integer")
        },
        Row {
            unit: Some(RU),
            description: Some("RU/s máximas del autoescalado."),
            ..row(AUTOSCALE_KEY, max.map(|n| n.to_string()), "integer")
        },
    ]
}

/// The indexing policy with its path lists in order, so two equal
/// policies read the same.
fn indexing(p: &Value) -> Value {
    let mut p = p.clone();
    for k in ["includedPaths", "excludedPaths"] {
        if let Some(l) = p.get_mut(k).and_then(Value::as_array_mut) {
            l.sort_by(|a, b| text(&a["path"]).cmp(&text(&b["path"])));
        }
    }
    p
}

/// A container's settings from its resource and its offer.
fn container(c: &Value, offer: Option<&Value>) -> Vec<Row> {
    let get = |k: &str| c.get(k).filter(|v| !v.is_null());
    let mut out = vec![
        Row {
            default: Some(r#"{"automatic":true,"excludedPaths":[{"path":"/\"_etag\"/?"}],"includedPaths":[{"path":"/*"}],"indexingMode":"consistent"}"#),
            description: Some("Cambiarla reindexa el contenedor en segundo plano."),
            ..row(INDEXING, get(INDEXING).map(|p| indexing(p).to_string()), "string")
        },
        Row {
            unit: Some("s"),
            description: Some("Sin valor: sin TTL. -1: TTL activado, sin vencimiento salvo el «ttl» de cada documento."),
            ..row(TTL, get(TTL).map(text), "integer")
        },
        Row {
            default: Some("[]"),
            ..row(
                COMPUTED,
                Some(get(COMPUTED).map(text).unwrap_or_else(|| "[]".into())),
                "string",
            )
        },
        Row {
            default: Some("Geography"),
            ..row(
                GEOSPATIAL,
                get(GEOSPATIAL)
                    .and_then(|g| g.get("type"))
                    .map(text),
                "enum",
            )
        },
    ];
    for (k, kind) in [
        (ANALYTICAL_TTL, "integer"),
        (FULL_TEXT, "string"),
        (CHANGE_FEED, "string"),
    ] {
        if let Some(v) = get(k) {
            out.push(Row {
                unit: (k == ANALYTICAL_TTL).then_some("s"),
                ..row(k, Some(text(v)), kind)
            });
        }
    }
    for k in FIXED {
        if let Some(v) = get(k) {
            out.push(Row {
                read_only: true,
                description: Some("Se fija al crear el contenedor."),
                ..row(k, Some(text(v)), "string")
            });
        }
    }
    out.extend(throughput_rows(offer));
    out
}

fn setting(prefix: Option<&str>, category: &str, r: Row) -> Setting {
    let name = match prefix {
        Some(p) => format!("{p}/{}", r.name),
        None => r.name.to_string(),
    };
    Setting {
        category: Some(category.into()),
        kind: Some(r.kind.into()),
        unit: r.unit.map(str::to_string),
        default: r.default.map(str::to_string),
        description: r.description.map(str::to_string),
        restart: (!r.read_only).then_some(false),
        read_only: r.read_only,
        ..Setting::database(name, r.value)
    }
}

fn emulator(base: &str, id: &str) -> bool {
    let host = reqwest::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]" | "::1")
        || matches!(id, "localhost" | "cosmosdev")
}

pub(crate) async fn read(s: &mut CosmosSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        version: API_VERSION.into(),
        ..Default::default()
    };
    match s.call(Method::GET, "", "", "/", None, &[]).await {
        Ok(r) => {
            if let Some(g) = r.gateway {
                out.version = g.strip_prefix("version=").unwrap_or(&g).to_string();
            }
            let id = r.body.get("id").and_then(Value::as_str).unwrap_or_default();
            out.edition = Some(
                if emulator(&s.base, id) {
                    "Emulador de Azure Cosmos DB (NoSQL)"
                } else {
                    "Azure Cosmos DB for NoSQL"
                }
                .into(),
            );
            out.settings.extend(account(&r.body));
        }
        Err(e) if fatal(&e) => return Err(e),
        Err(e) => out
            .notes
            .push(format!("No se pudo leer la cuenta (GET /): {e}")),
    }
    out.notes.push(
        "Lo que se configura en Azure Resource Manager (modo de capacidad, copias de seguridad, \
         red y firewall, CORS, claves, Synapse Link, cifrado con clave propia) no se lee con la \
         clave de la cuenta: no se compara."
            .into(),
    );

    let db = database
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| s.db.clone());
    if db.is_empty() {
        return Ok(out);
    }
    let resource = match s.database_resource(&db).await {
        Ok(r) => r,
        Err(e) if fatal(&e) => return Err(e),
        Err(e) => {
            out.notes.push(format!("No se pudo leer la base {db}: {e}"));
            return Ok(out);
        }
    };
    let containers = match s
        .list(
            &format!("/dbs/{}/colls", enc(&db)),
            "colls",
            &format!("dbs/{db}"),
            "DocumentCollections",
        )
        .await
    {
        Ok(c) => c,
        Err(e) if fatal(&e) => return Err(e),
        Err(e) => {
            out.notes
                .push(format!("No se pudieron leer los contenedores de {db}: {e}"));
            Vec::new()
        }
    };
    let offers = s.offers().await;
    if offers.is_empty() {
        out.notes.push(
            "La cuenta no tiene throughput aprovisionado (serverless o emulador): no hay RU/s que \
             comparar."
                .into(),
        );
    }
    let offer_of = |v: &Value| {
        let rid = v.get("_rid").and_then(Value::as_str)?;
        offers
            .iter()
            .find(|o| o.get("offerResourceId").and_then(Value::as_str) == Some(rid))
    };
    for r in throughput_rows(offer_of(&resource)) {
        out.settings.push(setting(None, DATABASE, r));
    }
    let mut containers: Vec<&Value> = containers.iter().collect();
    containers.sort_by_key(|c| text(&c["id"]));
    for c in containers {
        let Some(id) = c.get("id").and_then(Value::as_str) else {
            continue;
        };
        for r in container(c, offer_of(c)) {
            out.settings.push(setting(Some(id), id, r));
        }
    }
    Ok(out)
}

/// What the script does with one container setting's new value.
enum Change {
    Set(Value),
    Skip(String),
}

fn container_change(setting: &str, value: Option<&str>) -> Change {
    let json = |v: &str| serde_json::from_str::<Value>(v).ok();
    let int = |v: &str| v.trim().parse::<i64>().ok().map(Value::from);
    let bad = || Change::Skip("el valor no es el que espera Cosmos DB".into());
    match (setting, value) {
        (INDEXING, Some(v)) => json(v)
            .filter(Value::is_object)
            .map_or_else(bad, Change::Set),
        (INDEXING, None) => Change::Set(json!({
            "indexingMode": "consistent",
            "automatic": true,
            "includedPaths": [{ "path": "/*" }],
            "excludedPaths": [],
        })),
        (TTL, Some(v)) => int(v).map_or_else(bad, Change::Set),
        (TTL, None) => Change::Set(Value::Null),
        (ANALYTICAL_TTL, Some(v)) => int(v).map_or_else(bad, Change::Set),
        (ANALYTICAL_TTL, None) => {
            Change::Skip("el almacén analítico no se desactiva una vez activado".into())
        }
        (COMPUTED, v) => json(v.unwrap_or("[]"))
            .filter(Value::is_array)
            .map_or_else(bad, Change::Set),
        (GEOSPATIAL, v) => Change::Set(json!({ "type": v.unwrap_or("Geography") })),
        (FULL_TEXT | CHANGE_FEED, Some(v)) => json(v)
            .filter(Value::is_object)
            .map_or_else(bad, Change::Set),
        (FULL_TEXT | CHANGE_FEED, None) => Change::Set(Value::Null),
        (k, _) if FIXED.contains(&k) => Change::Skip("se fija al crear el contenedor".into()),
        _ => Change::Skip("no se cambia con ALTER CONTAINER".into()),
    }
}

/// One ALTER's body: its settings plus the throughput, which needs a
/// value (a resource without one can't drop its offer).
#[derive(Default)]
struct Body {
    keys: Map<String, Value>,
    /// Throughput settings without a value: fine when the other mode comes.
    unset: Vec<String>,
}

fn throughput_change(
    body: &mut Body,
    name: &str,
    key: &str,
    value: Option<&str>,
    warnings: &mut Vec<String>,
) {
    match value {
        None => body.unset.push(name.to_string()),
        Some(v) => match v.trim().parse::<u64>() {
            Ok(n) => {
                body.keys.insert(key.to_string(), n.into());
            }
            Err(_) => warnings.push(format!(
                "«{name}»: «{v}» no es un número de RU/s: quedó afuera."
            )),
        },
    }
}

/// The statements that give the database and its containers `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut database = Body::default();
    let mut containers: BTreeMap<String, Body> = BTreeMap::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        let value = c.value.as_deref();
        if c.scope == SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}» es de la cuenta: se cambia en Azure (portal, CLI o ARM), no con un \
                 comando: quedó afuera."
            ));
            continue;
        }
        if c.scope != SCOPE_DATABASE {
            out.warnings.push(format!(
                "«{name}»: alcance «{}» desconocido: quedó afuera.",
                c.scope
            ));
            continue;
        }
        let Some((coll, setting)) = name.split_once('/') else {
            match name {
                MANUAL_KEY | AUTOSCALE_KEY => {
                    throughput_change(&mut database, name, name, value, &mut out.warnings)
                }
                _ => out.warnings.push(format!(
                    "«{name}» no se cambia con un comando: quedó afuera."
                )),
            }
            continue;
        };
        let body = containers.entry(coll.to_string()).or_default();
        if matches!(setting, MANUAL_KEY | AUTOSCALE_KEY) {
            throughput_change(body, name, setting, value, &mut out.warnings);
            continue;
        }
        match container_change(setting, value) {
            Change::Set(v) => {
                body.keys.insert(setting.to_string(), v);
            }
            Change::Skip(why) => out.warnings.push(format!("«{name}»: {why}: quedó afuera.")),
        }
    }

    let mut throughput = false;
    let mut indexing = false;
    let mut finish = |body: Body, statement: String, warnings: &mut Vec<String>| {
        let ru = body.keys.contains_key(MANUAL_KEY) || body.keys.contains_key(AUTOSCALE_KEY);
        if !ru {
            for n in body.unset {
                warnings.push(format!(
                    "«{n}»: el throughput propio no se quita después de crear el recurso: \
                     quedó afuera."
                ));
            }
        }
        if body.keys.is_empty() {
            return None;
        }
        throughput |= ru;
        indexing |= body.keys.contains_key(INDEXING);
        Some(format!("{statement} {}", Value::Object(body.keys)))
    };
    match changes.database.as_deref().filter(|d| !d.is_empty()) {
        Some(db) => {
            if let Some(st) = finish(
                database,
                format!("ALTER DATABASE {}", q(db)),
                &mut out.warnings,
            ) {
                out.statements.push(st);
            }
        }
        None if !database.keys.is_empty() || !database.unset.is_empty() => out
            .warnings
            .push("El throughput de la base necesita saber qué base es: quedó afuera.".into()),
        None => {}
    }
    for (coll, body) in containers {
        if let Some(st) = finish(
            body,
            format!("ALTER CONTAINER {}", q(&coll)),
            &mut out.warnings,
        ) {
            out.statements.push(st);
        }
    }
    if indexing {
        out.warnings.push(
            "Cambiar la política de indexación reindexa el contenedor en segundo plano: consume \
             RU y, hasta que termina, las consultas que dependen de los índices nuevos pueden \
             dar resultados incompletos."
                .into(),
        );
    }
    if throughput {
        out.warnings.push(
            "Cambiar las RU/s cambia el costo por hora; pasar entre manual y autoescalado cambia \
             cómo se cobra, y subir mucho puede tardar mientras el servicio reparte particiones."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: Cosmos DB no tiene extensiones: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::{parse_admin, Admin};
    use dbine_driver::settings::SettingChange;

    fn change(name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    #[test]
    fn one_alter_per_resource() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change("autoscaleMaxThroughput", Some("4000")),
                change("throughput", None),
                change("items/defaultTtl", None),
                change(
                    "items/indexingPolicy",
                    Some(r#"{"indexingMode":"consistent","includedPaths":[{"path":"/*"}],"excludedPaths":[{"path":"/big/*"}]}"#),
                ),
                change("items/throughput", Some("800")),
                change("items/autoscaleMaxThroughput", None),
                change("items/geospatialConfig", Some("Geometry")),
                change("items/partitionKey", Some(r#"{"paths":["/x"]}"#)),
                change("my \"c\"/computedProperties", None),
                change("my \"c\"/throughput", None),
                change("my \"c\"/autoscaleMaxThroughput", None),
                change("other/analyticalStorageTtl", None),
                SettingChange {
                    scope: SCOPE_SERVER.into(),
                    ..change("userConsistencyPolicy.defaultConsistencyLevel", Some("Strong"))
                },
            ],
            extensions: vec![],
        })
        .unwrap();
        let body = |i: usize| -> Value {
            let st = &s.statements[i];
            serde_json::from_str(&st[st.find(" {").unwrap()..]).unwrap()
        };
        assert_eq!(s.statements.len(), 3, "{:?}", s.statements);
        assert!(s.statements[0].starts_with("ALTER DATABASE \"ventas\" {"));
        assert_eq!(body(0), json!({ "autoscaleMaxThroughput": 4000 }));
        assert!(s.statements[1].starts_with("ALTER CONTAINER \"items\" {"));
        assert_eq!(
            body(1),
            json!({
                "defaultTtl": null,
                "indexingPolicy": {"indexingMode": "consistent", "includedPaths": [{"path": "/*"}], "excludedPaths": [{"path": "/big/*"}]},
                "throughput": 800,
                "geospatialConfig": {"type": "Geometry"},
            })
        );
        assert!(s.statements[2].starts_with("ALTER CONTAINER \"my \"\"c\"\"\" {"));
        assert_eq!(body(2), json!({ "computedProperties": [] }));
        // Every statement is one the driver runs.
        for st in &s.statements {
            assert!(
                matches!(
                    parse_admin(st).unwrap(),
                    Some(Admin::AlterContainer { .. } | Admin::AlterDatabase { .. })
                ),
                "{st}"
            );
        }
        let all = s.warnings.join("\n");
        for w in [
            "items/partitionKey",
            "my \"c\"/throughput",
            "my \"c\"/autoscaleMaxThroughput",
            "other/analyticalStorageTtl",
            "defaultConsistencyLevel",
            "reindexa",
            "costo",
        ] {
            assert!(all.contains(w), "{w}: {all}");
        }
        assert!(!all.contains("items/autoscaleMaxThroughput"), "{all}");
    }

    #[test]
    fn database_throughput_needs_the_database() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![change("throughput", Some("400"))],
            extensions: vec![],
        })
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("qué base"));
    }

    #[test]
    fn reads_account_and_containers() {
        let a = json!({
            "id": "cuenta", "_rid": "x", "media": "//media/",
            "enableMultipleWriteLocations": false,
            "writableLocations": [{ "name": "East US", "databaseAccountEndpoint": "https://a/" }],
            "userConsistencyPolicy": { "defaultConsistencyLevel": "Session", "maxIntervalInSeconds": 5 },
            "queryEngineConfiguration": "{\"maxJoinsPerSqlQuery\":10,\"sqlAllowLike\":true}"
        });
        let got = account(&a);
        let get = |n: &str| {
            got.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert_eq!(
            get("writableLocations").value.as_deref(),
            Some(r#"["East US"]"#)
        );
        let level = get("userConsistencyPolicy.defaultConsistencyLevel");
        assert_eq!(level.kind.as_deref(), Some("enum"));
        assert_eq!(level.default.as_deref(), Some("Session"));
        assert!(level.read_only);
        assert_eq!(
            get("userConsistencyPolicy.maxIntervalInSeconds")
                .unit
                .as_deref(),
            Some("s")
        );
        assert_eq!(
            get("queryEngineConfiguration.maxJoinsPerSqlQuery")
                .value
                .as_deref(),
            Some("10")
        );
        assert!(get("id").host_specific);
        assert!(!got.iter().any(|s| s.name == "media" || s.name == "_rid"));

        let c = json!({
            "id": "items", "_rid": "r1",
            "partitionKey": { "paths": ["/pk"], "kind": "Hash" },
            "indexingPolicy": { "indexingMode": "consistent", "includedPaths": [{ "path": "/*" }],
                "excludedPaths": [{ "path": "/z/*" }, { "path": "/a/*" }] },
            "defaultTtl": -1
        });
        let offer = json!({ "offerResourceId": "r1", "content": { "offerAutopilotSettings": { "maxThroughput": 4000 } } });
        let rows = container(&c, Some(&offer));
        let get = |n: &str| {
            rows.iter()
                .find(|r| r.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert_eq!(get(TTL).value.as_deref(), Some("-1"));
        assert!(get(INDEXING)
            .value
            .as_deref()
            .unwrap()
            .contains(r#"[{"path":"/a/*"},{"path":"/z/*"}]"#));
        assert!(get("partitionKey").read_only);
        assert_eq!(get(MANUAL_KEY).value, None);
        assert_eq!(get(AUTOSCALE_KEY).value.as_deref(), Some("4000"));
        assert_eq!(get(COMPUTED).value.as_deref(), Some("[]"));
        assert_eq!(get(GEOSPATIAL).value, None);
        assert!(!rows.iter().any(|r| r.name == ANALYTICAL_TTL));
    }

    #[test]
    fn alter_bodies() {
        assert!(matches!(
            parse_admin("ALTER CONTAINER \"c\" {\"defaultTtl\": null, \"throughput\": 400}").unwrap(),
            Some(Admin::AlterContainer { ref name, ref body }) if name == "c" && body.len() == 2
        ));
        let e = parse_admin("ALTER CONTAINER c {\"partitionKey\": {}}").unwrap_err();
        assert!(e.to_string().contains("se fija al crear"), "{e}");
        assert!(parse_admin("ALTER CONTAINER c {\"nope\": 1}").is_err());
        assert!(parse_admin("ALTER CONTAINER c {}").is_err());
        assert!(parse_admin("ALTER CONTAINER c {\"throughput\": \"400\"}").is_err());
        assert!(parse_admin(
            "ALTER DATABASE d {\"throughput\": 400, \"autoscaleMaxThroughput\": 4000}"
        )
        .is_err());
        assert!(parse_admin("ALTER DATABASE d {\"defaultTtl\": 1}").is_err());
        assert!(matches!(
            parse_admin("alter database \"d\" {\"autoscaleMaxThroughput\": 4000}").unwrap(),
            Some(Admin::AlterDatabase { ref name, .. }) if name == "d"
        ));
    }
}
