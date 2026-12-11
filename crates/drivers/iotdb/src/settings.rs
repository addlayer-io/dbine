//! "Comparar configuración" (docs/config-compare.md) for Apache IoTDB and
//! TimechoDB, 1.x and 2.x alike:
//!
//! - **Server:** `SHOW VARIABLES`, the cluster's parameters (the only part
//!   of `iotdb-system.properties` a connection can read), under the names
//!   `SET CONFIGURATION` takes (`DataReplicationFactor` →
//!   `data_replication_factor`), with the effect a change has as the
//!   properties template says (`hot_reload`, `restart`, `first_start`).
//! - **Database:** its row of `SHOW DATABASES DETAILS` and its TTL (see
//!   [`crate::properties`]): the TTL and the region group counts change,
//!   the replication factors and time partitions are fixed at creation.
//! - **Extensions:** the UDFs (`SHOW FUNCTIONS` without the built-ins) and
//!   the pipe plugins (`SHOW PIPEPLUGINS` without the built-ins) registered
//!   in the cluster. Neither has a version.
//! - **Script:** `SET CONFIGURATION "key"="value"` (IoTDB 1.3.2 and older
//!   don't have it), `SET TTL`/`UNSET TTL`, `ALTER DATABASE … WITH` and
//!   `DROP FUNCTION`/`DROP PIPEPLUGIN`.

use crate::properties::{alter, human_ms};
use crate::{database_path, node, IotDbSession, Table};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value as J;
use std::collections::BTreeMap;

/// When a parameter's change takes effect (the template's `effectiveMode`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// At once (`hot_reload`).
    Hot,
    /// When the node restarts (`restart`).
    Restart,
    /// Fixed when the cluster was first started (`first_start`).
    First,
    /// The template doesn't say (1.x's own parameters).
    Unknown,
}

/// `SHOW VARIABLES`' names, the keys `SET CONFIGURATION` takes, and what
/// `iotdb-system.properties.template` (2.0.5) says of them.
struct Param {
    shown: &'static str,
    key: &'static str,
    mode: Mode,
    kind: &'static str,
    unit: Option<&'static str>,
    default: Option<&'static str>,
    description: &'static str,
}

const fn p(
    shown: &'static str,
    key: &'static str,
    mode: Mode,
    kind: &'static str,
    unit: Option<&'static str>,
    default: Option<&'static str>,
    description: &'static str,
) -> Param {
    Param {
        shown,
        key,
        mode,
        kind,
        unit,
        default,
        description,
    }
}

const PARAMS: &[Param] = &[
    p(
        "ClusterName",
        "cluster_name",
        Mode::Hot,
        "string",
        None,
        Some("defaultCluster"),
        "Nombre del clúster.",
    ),
    p(
        "DataReplicationFactor",
        "data_replication_factor",
        Mode::First,
        "integer",
        None,
        Some("1"),
        "Réplicas de los datos de las bases que no indican otra cantidad.",
    ),
    p(
        "SchemaReplicationFactor",
        "schema_replication_factor",
        Mode::First,
        "integer",
        None,
        Some("1"),
        "Réplicas del esquema de las bases que no indican otra cantidad.",
    ),
    p(
        "DataRegionConsensusProtocolClass",
        "data_region_consensus_protocol_class",
        Mode::First,
        "string",
        None,
        Some("org.apache.iotdb.consensus.iot.IoTConsensus"),
        "Protocolo de consenso de las regiones de datos.",
    ),
    p(
        "SchemaRegionConsensusProtocolClass",
        "schema_region_consensus_protocol_class",
        Mode::First,
        "string",
        None,
        Some("org.apache.iotdb.consensus.ratis.RatisConsensus"),
        "Protocolo de consenso de las regiones de esquema.",
    ),
    p(
        "ConfigNodeConsensusProtocolClass",
        "config_node_consensus_protocol_class",
        Mode::First,
        "string",
        None,
        Some("org.apache.iotdb.consensus.ratis.RatisConsensus"),
        "Protocolo de consenso de los ConfigNodes.",
    ),
    p(
        "TimePartitionOrigin",
        "time_partition_origin",
        Mode::First,
        "integer",
        Some("ms"),
        Some("0"),
        "Origen de las particiones por tiempo.",
    ),
    p(
        "TimePartitionInterval",
        "time_partition_interval",
        Mode::First,
        "integer",
        Some("ms"),
        Some("604800000"),
        "Duración de cada partición por tiempo.",
    ),
    p(
        "DefaultTTL(ms)",
        "default_ttl_in_ms",
        Mode::Unknown,
        "integer",
        Some("ms"),
        None,
        "Vida de los datos de las bases sin TTL propio (IoTDB 1.x).",
    ),
    p(
        "ReadConsistencyLevel",
        "read_consistency_level",
        Mode::Restart,
        "enum",
        None,
        Some("strong"),
        "Consistencia de las lecturas: strong o weak.",
    ),
    p(
        "SchemaRegionPerDataNode",
        "schema_region_per_data_node",
        Mode::Restart,
        "real",
        None,
        None,
        "Regiones de esquema por DataNode que busca el balanceo.",
    ),
    p(
        "DataRegionPerDataNode",
        "data_region_per_data_node",
        Mode::Restart,
        "real",
        None,
        None,
        "Regiones de datos por DataNode que busca el balanceo (0: la mitad de los núcleos).",
    ),
    p(
        "SeriesSlotNum",
        "series_slot_num",
        Mode::First,
        "integer",
        None,
        Some("1000"),
        "Cantidad de ranuras en que se reparten las series.",
    ),
    p(
        "SeriesSlotExecutorClass",
        "series_partition_executor_class",
        Mode::First,
        "string",
        None,
        Some("org.apache.iotdb.commons.partition.executor.hash.BKDRHashExecutor"),
        "Función que asigna cada serie a su ranura.",
    ),
    p(
        "DiskSpaceWarningThreshold",
        "disk_space_warning_threshold",
        Mode::Restart,
        "real",
        None,
        Some("0.05"),
        "Fracción de disco libre por debajo de la cual el nodo pasa a solo lectura.",
    ),
    p(
        "TimestampPrecision",
        "timestamp_precision",
        Mode::First,
        "enum",
        None,
        Some("ms"),
        "Precisión de las marcas de tiempo: ms, us o ns.",
    ),
];

fn by_key(key: &str) -> Option<&'static Param> {
    PARAMS.iter().find(|p| p.key == key)
}

/// `CamelCase` (and a trailing `(unit)`) as `snake_case`, for a variable
/// the table above doesn't know.
fn snake(shown: &str) -> String {
    let base = shown.split('(').next().unwrap_or(shown);
    let mut out = String::new();
    for (i, c) in base.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn guess_kind(v: &str) -> &'static str {
    if v == "true" || v == "false" {
        "bool"
    } else if v.parse::<i64>().is_ok() {
        "integer"
    } else if v.parse::<f64>().is_ok() {
        "real"
    } else {
        "string"
    }
}

/// One row of `SHOW VARIABLES` as a server setting.
pub(crate) fn variable(shown: &str, value: Option<String>) -> Setting {
    let param = PARAMS.iter().find(|p| p.shown == shown);
    let name = param.map_or_else(|| snake(shown), |p| p.key.to_string());
    match param {
        Some(p) => Setting {
            kind: Some(p.kind.into()),
            unit: p.unit.map(str::to_string),
            default: p.default.map(str::to_string),
            description: Some(p.description.into()),
            source: Some("SHOW VARIABLES".into()),
            restart: match p.mode {
                Mode::Hot => Some(false),
                Mode::Restart => Some(true),
                Mode::First | Mode::Unknown => None,
            },
            read_only: p.mode == Mode::First,
            ..Setting::server(name, value)
        },
        None => Setting {
            kind: value.as_deref().map(|v| guess_kind(v).into()),
            source: Some("SHOW VARIABLES".into()),
            ..Setting::server(name, value)
        },
    }
}

/// `SHOW DATABASES DETAILS` columns that are state, not options (the
/// region groups the database has now), or shown elsewhere.
const NOT_OPTIONS: &[&str] = &[
    "Database",
    "TTL",
    "SchemaRegionGroupNum",
    "DataRegionGroupNum",
];

/// What `ALTER DATABASE … WITH` changes, from the column of its value.
const REGION_GROUPS: &[(&str, &str)] = &[
    ("MinSchemaRegionGroupNum", "schema_region_group_num"),
    ("MinDataRegionGroupNum", "data_region_group_num"),
];

/// The database's options: its TTL (as [`crate::properties`] shows it),
/// the region group counts, and the rest of its row, fixed.
pub(crate) fn database_options(row: &BTreeMap<String, String>, ttl: &str) -> Vec<Setting> {
    let mut out = vec![Setting {
        kind: Some("string".into()),
        description: Some(
            "Vida de los datos: vacía sin regla propia, INF si no vencen (SET TTL).".into(),
        ),
        source: Some("SHOW DATABASES DETAILS".into()),
        restart: Some(false),
        ..Setting::database("ttl", Some(ttl.to_string()).filter(|t| !t.is_empty()))
    }];
    for (col, value) in row {
        if NOT_OPTIONS.contains(&col.as_str()) || value.is_empty() {
            continue;
        }
        let alter_key = REGION_GROUPS
            .iter()
            .find(|(c, _)| c == col)
            .map(|(_, k)| *k);
        let name = alter_key.map_or_else(|| snake(col), str::to_string);
        let ms = col.starts_with("TimePartition");
        out.push(Setting {
            kind: Some(guess_kind(value).into()),
            unit: ms.then(|| "ms".into()),
            description: Some(match alter_key {
                Some(_) => "ALTER DATABASE … WITH; con la política CUSTOM del clúster es la \
                            cantidad exacta, con AUTO el mínimo."
                    .into(),
                None if ms => format!(
                    "{col}, se fija al crear la base ({}).",
                    value.parse::<u64>().map(human_ms).unwrap_or_default()
                ),
                None => format!("{col}, se fija al crear la base."),
            }),
            source: Some("SHOW DATABASES DETAILS".into()),
            restart: alter_key.map(|_| false),
            read_only: alter_key.is_none(),
            // The cluster computes the maximums from its DataNodes.
            host_specific: col.starts_with("Max"),
            ..Setting::database(name, Some(value.clone()))
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Column → text of every row.
fn records(t: &Table) -> Vec<BTreeMap<String, String>> {
    t.rows
        .iter()
        .map(|r| {
            t.columns
                .iter()
                .zip(r)
                .map(|(c, v)| {
                    let v = match v {
                        J::String(s) => s.clone(),
                        J::Null => String::new(),
                        v => v.to_string(),
                    };
                    (c.name.clone(), v)
                })
                .collect()
        })
        .collect()
}

const UDF: &str = "UDF";
const PIPE_PLUGIN: &str = "pipe plugin";

/// The UDFs and pipe plugins someone registered (not the built-ins).
pub(crate) fn extensions(
    functions: &[BTreeMap<String, String>],
    plugins: &[BTreeMap<String, String>],
) -> Vec<Extension> {
    let get = |r: &BTreeMap<String, String>, k: &str| r.get(k).cloned().unwrap_or_default();
    let mut out: Vec<Extension> = functions
        .iter()
        .filter(|r| {
            let t = get(r, "FunctionType").to_ascii_lowercase();
            !t.is_empty() && !t.starts_with("built-in") && t != "native"
        })
        .map(|r| Extension {
            scope: SCOPE_SERVER.into(),
            name: get(r, "FunctionName"),
            version: None,
            kind: UDF.into(),
            status: r.get("State").filter(|s| !s.is_empty()).cloned(),
        })
        .chain(
            plugins
                .iter()
                .filter(|r| !get(r, "PluginType").eq_ignore_ascii_case("builtin"))
                .map(|r| Extension {
                    scope: SCOPE_SERVER.into(),
                    name: get(r, "PluginName"),
                    version: None,
                    kind: PIPE_PLUGIN.into(),
                    status: None,
                }),
        )
        .filter(|e| !e.name.is_empty())
        .collect();
    out.sort_by(|a, b| (&a.kind, &a.name).cmp(&(&b.kind, &b.name)));
    out
}

/// A failure that only means "can't read that": the server answered.
fn unreadable(e: &Error) -> bool {
    matches!(e, Error::Query(_) | Error::Unsupported(_))
}

pub(crate) async fn read(s: &IotDbSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: Some(s.product.to_string()),
        ..Default::default()
    };
    let version = records(&s.query("SHOW VERSION", 10).await?);
    if let Some(v) = version.first() {
        let get = |k: &str| v.get(k).cloned().unwrap_or_default();
        out.version = match get("BuildInfo") {
            b if b.is_empty() => get("Version"),
            b => format!("{} ({b})", get("Version")),
        };
    }
    match s.query("SHOW VARIABLES", 1000).await {
        Ok(t) => {
            out.settings = records(&t)
                .iter()
                .filter_map(|r| {
                    let shown = r.get("Variable")?;
                    Some(variable(shown, r.get("Value").cloned()))
                })
                .collect();
        }
        Err(e) if unreadable(&e) => out.notes.push(format!(
            "No se pudieron leer los parámetros del clúster: {e}"
        )),
        Err(e) => return Err(e),
    }
    out.notes.push(
        "IoTDB solo deja leer por SQL los parámetros del clúster (SHOW VARIABLES): el resto de \
         iotdb-system.properties de cada nodo no se compara."
            .into(),
    );
    let mut lists = Vec::new();
    for sql in ["SHOW FUNCTIONS", "SHOW PIPEPLUGINS"] {
        lists.push(match s.query(sql, 10_000).await {
            Ok(t) => records(&t),
            Err(e) if unreadable(&e) => {
                out.notes.push(format!("No se pudo leer {sql}: {e}"));
                Vec::new()
            }
            Err(e) => return Err(e),
        });
    }
    out.extensions = extensions(&lists[0], &lists[1]);
    if let Some(db) = database.filter(|d| !d.trim().is_empty()) {
        match s.database_details(&database_path(db)).await {
            Ok((row, ttl)) => out.settings.extend(database_options(&row, &ttl)),
            Err(e) if unreadable(&e) => out
                .notes
                .push(format!("No se pudieron leer las opciones de la base: {e}")),
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

/// A value `SET CONFIGURATION` can take between double quotes.
fn quotable(v: &str) -> bool {
    !v.contains('"') && !v.contains('\\') && !v.chars().any(char::is_control)
}

/// An extension's name as one identifier. [`node`] keeps a name that starts
/// and ends with a backquote as it is (a path read from the server is
/// already quoted), but an extension's name is the server's catalog text:
/// one with a backquote in it is quoted whole, its own backquotes doubled.
fn extension_name(name: &str) -> String {
    if name.contains('`') {
        format!("`{}`", name.replace('`', "``"))
    } else {
        node(name)
    }
}

/// The statements that give the cluster and `changes.database` the
/// settings in `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut set_configuration = false;
    let mut db_changes = BTreeMap::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope == SCOPE_DATABASE {
            match (name, &c.value) {
                ("ttl", v) => {
                    db_changes.insert("ttl".to_string(), v.clone().unwrap_or_default());
                }
                ("schema_region_group_num" | "data_region_group_num", Some(v)) => {
                    db_changes.insert(name.to_string(), v.clone());
                }
                ("schema_region_group_num" | "data_region_group_num", None) => {
                    out.warnings.push(format!(
                        "«{name}» de la base no tiene un valor por omisión al que volver: quedó \
                         afuera."
                    ))
                }
                _ => out.warnings.push(format!(
                    "«{name}» de la base se fija al crearla (CREATE DATABASE … WITH): quedó afuera."
                )),
            }
            continue;
        }
        let valid = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
        if !valid {
            out.warnings.push(format!(
                "«{name}» no es un parámetro de iotdb-system.properties: quedó afuera."
            ));
            continue;
        }
        let param = by_key(name);
        if param.is_some_and(|p| p.mode == Mode::First) {
            out.warnings.push(format!(
                "«{name}» se fija al iniciar el clúster por primera vez: quedó afuera."
            ));
            continue;
        }
        let value = match (&c.value, param.and_then(|p| p.default)) {
            (Some(v), _) => v.clone(),
            (None, Some(d)) => d.to_string(),
            (None, None) => {
                out.warnings.push(format!(
                    "«{name}»: IoTDB no tiene un RESET y no se conoce su valor por omisión: \
                     quedó afuera."
                ));
                continue;
            }
        };
        if !quotable(&value) {
            out.warnings.push(format!(
                "«{name}»: el valor tiene comillas o caracteres de control: quedó afuera."
            ));
            continue;
        }
        out.statements
            .push(format!("SET CONFIGURATION \"{name}\"=\"{value}\""));
        set_configuration = true;
        match param {
            Some(p) if p.mode == Mode::Restart => out.warnings.push(format!(
                "«{name}» queda escrito en iotdb-system.properties y rige cuando se reinicie cada \
                 nodo."
            )),
            Some(_) => {}
            None => out.warnings.push(format!(
                "«{name}»: IoTDB ignora (código 301) los parámetros que no se cambian en caliente \
                 ni al reiniciar."
            )),
        }
    }
    if set_configuration {
        out.warnings.push(
            "SET CONFIGURATION cambia todos los nodos y lo guarda en su iotdb-system.properties \
             (para uno solo, agregá ON <id del nodo>). IoTDB 1.3.2 y anteriores no lo tienen: \
             ahí se edita el archivo de cada nodo y se corre LOAD CONFIGURATION o se reinicia."
                .into(),
        );
    }
    if !db_changes.is_empty() {
        match changes.database.as_deref().filter(|d| !d.trim().is_empty()) {
            None => out
                .warnings
                .push("Hay opciones de la base y no se indicó cuál: quedaron afuera.".into()),
            Some(db) => {
                // A value it refuses leaves only itself out; the region
                // groups that pass go in one ALTER DATABASE.
                let mut ok = BTreeMap::new();
                for (k, v) in db_changes {
                    match alter(db, &BTreeMap::from([(k.clone(), v.clone())])) {
                        Ok(_) => {
                            ok.insert(k, v);
                        }
                        Err(e) => out.warnings.push(format!("«{k}»: {e}: quedó afuera.")),
                    }
                }
                out.statements.extend(alter(db, &ok)?);
                if ok.contains_key("ttl") {
                    out.warnings.push(
                        "Si la vida nueva es más corta, los datos más viejos que ella dejan de \
                         verse y se borran en la próxima compactación."
                            .into(),
                    );
                }
            }
        }
    }
    for e in &changes.extensions {
        let (drop, create) = match e.kind.as_str() {
            UDF => ("DROP FUNCTION", "CREATE FUNCTION"),
            PIPE_PLUGIN => ("DROP PIPEPLUGIN", "CREATE PIPEPLUGIN"),
            k => {
                out.warnings.push(format!(
                    "«{}» ({k}): IoTDB no tiene extensiones de ese tipo: quedó afuera.",
                    e.name
                ));
                continue;
            }
        };
        match e.action.as_str() {
            EXTENSION_REMOVE => {
                out.statements
                    .push(format!("{drop} {}", extension_name(&e.name)));
                out.warnings.push(format!(
                    "{drop} {}: las consultas o pipes que la usan dejan de funcionar.",
                    e.name
                ));
            }
            EXTENSION_INSTALL | EXTENSION_UPDATE => out.warnings.push(format!(
                "«{}»: se registra con {create} {} AS '<clase>' USING URI '<jar>' (la clase y el \
                 jar no se leen del origen); para cambiarla, primero {drop}: quedó afuera.",
                e.name,
                extension_name(&e.name)
            )),
            a => out.warnings.push(format!(
                "«{}»: acción desconocida «{a}»: quedó afuera.",
                e.name
            )),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn m(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: None,
        }
    }

    #[test]
    fn variables_options_and_extensions() {
        let v = variable("DataReplicationFactor", Some("1".into()));
        assert_eq!(v.name, "data_replication_factor");
        assert!(v.read_only);
        let c = variable("ClusterName", Some("x".into()));
        assert_eq!(
            (c.name.as_str(), c.restart, c.read_only),
            ("cluster_name", Some(false), false)
        );
        assert_eq!(
            variable("DiskSpaceWarningThreshold", None).restart,
            Some(true)
        );
        let ttl = variable("DefaultTTL(ms)", Some("9223372036854775807".into()));
        assert_eq!(
            (ttl.name.as_str(), ttl.unit.as_deref()),
            ("default_ttl_in_ms", Some("ms"))
        );
        assert_eq!((ttl.restart, ttl.read_only), (None, false));
        let new = variable("SomeNewThing", Some("0.5".into()));
        assert_eq!(
            (new.name.as_str(), new.kind.as_deref()),
            ("some_new_thing", Some("real"))
        );

        let db = database_options(
            &m(&[
                ("Database", "root.p"),
                ("SchemaReplicationFactor", "1"),
                ("TimePartitionInterval", "604800000"),
                ("SchemaRegionGroupNum", "1"),
                ("MinSchemaRegionGroupNum", "1"),
                ("MaxDataRegionGroupNum", "5"),
                ("MinDataRegionGroupNum", "2"),
            ]),
            "1w",
        );
        let get = |n: &str| db.iter().find(|s| s.name == n);
        assert_eq!(get("ttl").unwrap().value.as_deref(), Some("1w"));
        assert!(!get("ttl").unwrap().read_only);
        assert!(!get("schema_region_group_num").unwrap().read_only);
        assert_eq!(
            get("data_region_group_num").unwrap().value.as_deref(),
            Some("2")
        );
        assert!(get("schema_replication_factor").unwrap().read_only);
        assert_eq!(
            get("time_partition_interval").unwrap().unit.as_deref(),
            Some("ms")
        );
        assert!(get("max_data_region_group_num").unwrap().host_specific);
        assert!(get("database").is_none());
        assert_eq!(
            db.iter()
                .filter(|s| s.name.contains("region_group"))
                .count(),
            3
        );
        assert!(database_options(&m(&[]), "")
            .iter()
            .any(|s| s.name == "ttl" && s.value.is_none()));

        let ext = extensions(
            &[
                m(&[("FunctionName", "ABS"), ("FunctionType", "built-in UDTF")]),
                m(&[("FunctionName", "COUNT"), ("FunctionType", "native")]),
                m(&[
                    ("FunctionName", "MY_AVG"),
                    ("FunctionType", "external UDTF"),
                    ("State", "AVAILABLE"),
                ]),
            ],
            &[
                m(&[("PluginName", "IOTDB-SOURCE"), ("PluginType", "Builtin")]),
                m(&[("PluginName", "KAFKA-SINK"), ("PluginType", "External")]),
            ],
        );
        assert_eq!(ext.len(), 2);
        assert_eq!(
            (ext[0].name.as_str(), ext[0].kind.as_str()),
            ("MY_AVG", UDF)
        );
        assert_eq!(ext[0].status.as_deref(), Some("AVAILABLE"));
        assert_eq!(
            (ext[1].name.as_str(), ext[1].kind.as_str()),
            ("KAFKA-SINK", PIPE_PLUGIN)
        );
    }

    #[test]
    fn server_database_and_extension_script() {
        let s = script(&SettingsChanges {
            database: Some("planta".into()),
            settings: vec![
                change(SCOPE_SERVER, "cluster_name", Some("prod")),
                change(SCOPE_SERVER, "disk_space_warning_threshold", None),
                change(SCOPE_SERVER, "data_replication_factor", Some("3")),
                change(SCOPE_SERVER, "schema_region_per_data_node", None),
                change(SCOPE_SERVER, "x\"=\"y", Some("1")),
                change(SCOPE_SERVER, "read_consistency_level", Some("we\"ak")),
                change(SCOPE_DATABASE, "ttl", Some("7d")),
                change(SCOPE_DATABASE, "data_region_group_num", Some("3")),
                change(SCOPE_DATABASE, "schema_region_group_num", Some("0")),
                change(SCOPE_DATABASE, "time_partition_interval", Some("1")),
            ],
            extensions: vec![
                ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "my-udf".into(),
                    kind: UDF.into(),
                    version: None,
                    action: EXTENSION_REMOVE.into(),
                },
                ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "KAFKA".into(),
                    kind: PIPE_PLUGIN.into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                },
            ],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "SET CONFIGURATION \"cluster_name\"=\"prod\"",
                "SET CONFIGURATION \"disk_space_warning_threshold\"=\"0.05\"",
                "SET TTL TO root.planta 604800000",
                "ALTER DATABASE root.planta WITH DATA_REGION_GROUP_NUM=3",
                "DROP FUNCTION `my-udf`",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("«data_replication_factor» se fija"));
        assert!(has("«schema_region_per_data_node»"));
        assert!(has("«x\"=\"y»"));
        assert!(has("«read_consistency_level»"));
        assert!(has("«disk_space_warning_threshold» queda escrito"));
        assert!(has("«schema_region_group_num»"));
        assert!(has("«time_partition_interval»"));
        assert!(has("1.3.2"));
        assert!(has("CREATE PIPEPLUGIN KAFKA"));

        let unset = script(&SettingsChanges {
            database: Some("root.p".into()),
            settings: vec![change(SCOPE_DATABASE, "ttl", None)],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(unset.statements, vec!["UNSET TTL TO root.p"]);
    }

    /// A name that starts and ends with a backquote can't close its own
    /// identifier and start another statement.
    #[test]
    fn a_backquoted_extension_name_stays_inside_its_identifier() {
        let hostile = "`x`;DROP DATABASE root.**;`y`";
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![],
            extensions: [UDF, PIPE_PLUGIN]
                .into_iter()
                .map(|kind| ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: hostile.into(),
                    kind: kind.into(),
                    version: None,
                    action: EXTENSION_REMOVE.into(),
                })
                .collect(),
        })
        .unwrap();
        let q = "``x``;DROP DATABASE root.**;``y``";
        assert_eq!(
            s.statements,
            vec![
                format!("DROP FUNCTION `{q}`"),
                format!("DROP PIPEPLUGIN `{q}`")
            ]
        );
    }
}
