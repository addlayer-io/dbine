//! "Comparar configuración" (docs/config-compare.md) on LanceDB. It is an
//! embedded database: no server reports settings, so what's compared is
//! what the connection opens it with and what its tables carry.
//!
//! - Server: the LanceDB client's version, where the connection points
//!   (the edition), what new tables get (the `new_table_*` options: their
//!   Lance file format, v2 manifest paths, stable row ids), the other
//!   storage options (`aws_*`, `google_*`, `azure_*`, `allow_http`…, the
//!   secrets sealed), and LanceDB Cloud's region and Enterprise's URLs. The
//!   Lance and DataFusion libraries DBine runs them with are extensions.
//! - Database (a namespace): each table's Lance configuration,
//!   `<table>/<key>` (where the automatic cleanup of old versions lives),
//!   and the file format its data is written in, `<table>/format`. Its
//!   columns, indexes and schema metadata are "Comparar esquemas"'.
//!
//! The script sets and unsets the tables' configuration (`ALTER TABLE …
//! SET CONFIG` / `UNSET CONFIG`); the connection's options are changed in
//! its form and a table's format only by writing the table again, so those
//! are warnings.

use crate::config::{self, Place};
use crate::maint::{lit, pairs_text};
use crate::query::lance_err;
use crate::{facts, namespace, LanceSession};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{ConnectionConfig, Error, Result, SyncScript};
use std::collections::BTreeMap;

/// The storage options LanceDB takes for the tables it creates, not for
/// the object store; with their kind.
const NEW_TABLE: [(&str, &str); 3] = [
    ("new_table_data_storage_version", "enum"),
    ("new_table_enable_v2_manifest_paths", "bool"),
    ("new_table_enable_stable_row_ids", "bool"),
];

/// The setting that says a table's file format (not a config key).
const FORMAT: &str = "format";

/// What LanceDB does without each `new_table_*` option.
fn new_table_default(key: &str) -> String {
    let w = lance::dataset::WriteParams::default();
    match key {
        "new_table_data_storage_version" => {
            lancedb::connection::LanceFileVersion::default().to_string()
        }
        "new_table_enable_v2_manifest_paths" => w.enable_v2_manifest_paths.to_string(),
        _ => w.enable_stable_row_ids.to_string(),
    }
}

/// Options that hold a key, a token or a password.
fn secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    ["key", "secret", "token", "password", "sas", "credential"]
        .iter()
        .any(|s| k.contains(s))
}

/// Addresses and names that differ on every installation by nature.
fn host_specific(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [
        "endpoint",
        "url",
        "host",
        "proxy",
        "account",
        "container",
        "bucket",
        "path",
    ]
    .iter()
    .any(|s| k.contains(s))
}

/// The edition: where the connection points.
pub fn edition(place: &Place, enterprise: bool) -> &'static str {
    match place {
        Place::Local => "LanceDB OSS (carpeta local)",
        Place::ObjectStore => "LanceDB OSS (almacenamiento de objetos)",
        Place::Remote if enterprise => "LanceDB Enterprise",
        Place::Remote => "LanceDB Cloud",
    }
}

/// What the connection's form sets, as server settings: built when it
/// connects, the secrets already sealed, so the session keeps no copy.
pub fn connection_settings(cfg: &ConnectionConfig, place: &Place) -> Vec<Setting> {
    let given = |key: &str| {
        cfg.option(key)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    // Already parsed when it connected.
    let options = config::storage_options(cfg.option("storage_options").unwrap_or_default())
        .unwrap_or_default();
    let mut out = Vec::new();
    if *place != Place::Remote {
        for (key, kind) in NEW_TABLE {
            let set = options.iter().rev().find(|(k, _)| k == key);
            out.push(Setting {
                category: Some("new_table".into()),
                kind: Some(kind.into()),
                default: Some(new_table_default(key)),
                source: Some(if set.is_some() { "connection" } else { "default" }.into()),
                restart: Some(false),
                description: Some(format!(
                    "Lo que reciben las tablas nuevas (opción de almacenamiento {key} de la conexión)."
                )),
                ..Setting::server(
                    key,
                    Some(set.map_or_else(|| new_table_default(key), |(_, v)| v.clone())),
                )
            });
        }
    }
    for (key, value) in &options {
        if NEW_TABLE.iter().any(|(k, _)| k == key) {
            continue;
        }
        let mut s = Setting {
            category: Some("storage".into()),
            source: Some("connection".into()),
            host_specific: host_specific(key),
            restart: Some(false),
            ..Setting::server(format!("storage.{key}"), Some(value.clone()))
        };
        if secret(key) {
            s.seal();
        }
        out.push(s);
    }
    if *place == Place::Remote {
        out.push(Setting {
            category: Some("cloud".into()),
            source: Some(
                if given("region").is_some() {
                    "connection"
                } else {
                    "default"
                }
                .into(),
            ),
            default: Some("us-east-1".into()),
            restart: Some(false),
            description: Some("La región de la base en LanceDB Cloud.".into()),
            ..Setting::server(
                "region",
                Some(given("region").unwrap_or_else(|| "us-east-1".into())),
            )
        });
        for (key, what) in [
            ("host_override", "La URL de la API de LanceDB Enterprise."),
            (
                "sql_host_override",
                "El punto Flight SQL de LanceDB Enterprise.",
            ),
        ] {
            if let Some(v) = given(key) {
                out.push(Setting {
                    category: Some("cloud".into()),
                    source: Some("connection".into()),
                    host_specific: true,
                    restart: Some(false),
                    description: Some(what.into()),
                    ..Setting::server(key, Some(v))
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The libraries DBine reads and writes the tables with.
fn libraries() -> Vec<Extension> {
    let lib = |name: &str, version: String| Extension {
        scope: SCOPE_SERVER.into(),
        name: name.into(),
        version: Some(version),
        kind: "library".into(),
        status: None,
    };
    vec![
        lib(
            "datafusion",
            lancedb::datafusion::DATAFUSION_VERSION.to_string(),
        ),
        lib(
            "lance",
            lance::table::format::WriterVersion::default().version,
        ),
    ]
}

/// One table's configuration and file format.
pub fn table_settings(
    table: &str,
    config: &std::collections::HashMap<String, String>,
    format: &str,
) -> Vec<Setting> {
    let mut out = vec![Setting {
        category: Some(table.into()),
        kind: Some("string".into()),
        read_only: true,
        description: Some(
            "El formato de archivo de Lance de los datos de la tabla: cambia solo escribiéndola de nuevo."
                .into(),
        ),
        ..Setting::database(format!("{table}/{FORMAT}"), Some(format.into()))
    }];
    let sorted: BTreeMap<&String, &String> = config.iter().collect();
    for (k, v) in sorted {
        out.push(Setting {
            category: Some(table.into()),
            source: Some("table".into()),
            restart: Some(false),
            ..Setting::database(format!("{table}/{k}"), Some(v.clone()))
        });
    }
    out
}

impl LanceSession {
    pub(crate) async fn settings(&self, database: Option<&str>) -> Result<ServerSettings> {
        let mut out = ServerSettings {
            version: config::client_version(),
            edition: Some(edition(&self.place, self.enterprise).into()),
            settings: self.connection.clone(),
            ..Default::default()
        };
        if self.place == Place::Remote {
            out.notes.push(
                "LanceDB Cloud y Enterprise no informan su configuración ni sus versiones por la API: se comparan las opciones de la conexión."
                    .into(),
            );
        } else {
            out.extensions = libraries();
            out.notes.push(
                "LanceDB es una base embebida: su configuración es la de la conexión (sus opciones de almacenamiento) y la de cada tabla; Lance y DataFusion son las bibliotecas con que DBine la lee y la escribe."
                    .into(),
            );
        }
        let Some(name) = database else {
            return Ok(out);
        };
        if self.place == Place::Remote {
            out.notes.push(
                "La configuración de cada tabla de LanceDB Cloud y Enterprise no se lee por su API: quedó afuera."
                    .into(),
            );
            return Ok(out);
        }
        let ns = namespace::path_of(Some(name))?;
        let mut names = match self.db.table_names().namespace(ns.clone()).execute().await {
            Ok(n) => n,
            Err(e) => {
                out.notes.push(format!(
                    "No se pudieron listar las tablas de «{}»: {}",
                    namespace::name_of(&ns),
                    lance_err(e)
                ));
                return Ok(out);
            }
        };
        names.sort_by_key(|n| n.to_lowercase());
        if names.len() > facts::MAX_TABLES {
            out.notes.push(format!(
                "Se compara la configuración de las primeras {} tablas de {}.",
                facts::MAX_TABLES,
                names.len()
            ));
            names.truncate(facts::MAX_TABLES);
        }
        for table in names {
            let read = async {
                let t = self
                    .db
                    .open_table(&table)
                    .namespace(ns.clone())
                    .execute()
                    .await
                    .map_err(lance_err)?;
                let Some(n) = t.as_native() else {
                    return Ok(None);
                };
                let m = n.manifest().await.map_err(lance_err)?;
                Ok::<_, Error>(Some((
                    m.config.clone(),
                    m.data_storage_format.version.to_string(),
                )))
            };
            match read.await {
                Ok(Some((config, format))) => out
                    .settings
                    .extend(table_settings(&table, &config, &format)),
                Ok(None) => {}
                Err(Error::Query(e)) => out
                    .notes
                    .push(format!("No se pudo leer la tabla «{table}»: {e}")),
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}

/// One table's changes: the keys to set, with their values, and the keys
/// to unset.
type TableChanges = (Vec<(String, String)>, Vec<String>);

/// The statements that give the tables `changes`' configuration, and
/// warnings for what no statement changes.
pub fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut tables: BTreeMap<&str, TableChanges> = BTreeMap::new();
    let mut connection = Vec::new();
    for c in &changes.settings {
        if c.scope == SCOPE_SERVER {
            connection.push(c.name.as_str());
            continue;
        }
        if c.scope != SCOPE_DATABASE {
            out.warnings.push(format!(
                "«{}»: LanceDB no tiene configuración de alcance «{}»: quedó afuera.",
                c.name, c.scope
            ));
            continue;
        }
        let Some((table, key)) = c
            .name
            .split_once('/')
            .filter(|(t, k)| !t.is_empty() && !k.is_empty())
        else {
            out.warnings.push(format!(
                "«{}» no es la configuración de una tabla (<tabla>/<clave>): quedó afuera.",
                c.name
            ));
            continue;
        };
        if key == FORMAT {
            out.warnings.push(format!(
                "«{table}»: el formato de archivo de una tabla no cambia con una sentencia; hay que escribirla de nuevo (por ejemplo, copiarla a una tabla nueva creada con new_table_data_storage_version = {}).",
                c.value.as_deref().unwrap_or("?")
            ));
            continue;
        }
        let entry = tables.entry(table).or_default();
        match &c.value {
            Some(v) => entry.0.push((key.to_string(), v.clone())),
            None => entry.1.push(key.to_string()),
        }
    }
    for (table, (set, unset)) in tables {
        let name = dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, table);
        if !set.is_empty() {
            out.statements.push(format!(
                "ALTER TABLE {name} SET CONFIG {};",
                pairs_text(&set)
            ));
        }
        if !unset.is_empty() {
            let mut keys = unset;
            keys.sort();
            out.statements.push(format!(
                "ALTER TABLE {name} UNSET CONFIG ({});",
                keys.iter().map(|k| lit(k)).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    if !connection.is_empty() {
        out.warnings.push(format!(
            "Las opciones de la conexión no cambian con una sentencia: se cambian en su formulario (Opciones de almacenamiento; Región y URL del servidor para LanceDB Cloud y Enterprise) y valen al volver a conectar. Quedaron afuera: {}.",
            connection.join(", ")
        ));
    }
    if !changes.extensions.is_empty() {
        out.warnings.push(
            "Lance y DataFusion son las bibliotecas de DBine: cambian con su versión, no con una sentencia."
                .into(),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn cfg(host: &str, options: &[(&str, &str)]) -> ConnectionConfig {
        let mut c = ConnectionConfig {
            driver: "lancedb".into(),
            host: host.into(),
            ..Default::default()
        };
        for (k, v) in options {
            c.options.insert((*k).into(), (*v).into());
        }
        c
    }

    #[test]
    fn a_bucket_connection() {
        let c = cfg(
            "s3://bucket/db",
            &[(
                "storage_options",
                "aws_region=eu-west-1\naws_secret_access_key=hush\naws_endpoint=http://minio:9000\nnew_table_enable_stable_row_ids=true",
            )],
        );
        let s = connection_settings(&c, &Place::ObjectStore);
        let find = |n: &str| {
            s.iter()
                .find(|x| x.name == n)
                .unwrap_or_else(|| panic!("{n} missing"))
        };
        let format = find("new_table_data_storage_version");
        assert_eq!(format.source.as_deref(), Some("default"));
        assert_eq!(format.value, format.default);
        let rows = find("new_table_enable_stable_row_ids");
        assert_eq!(rows.value.as_deref(), Some("true"));
        assert_eq!(rows.default.as_deref(), Some("false"));
        assert_eq!(rows.source.as_deref(), Some("connection"));
        assert_eq!(
            find("new_table_enable_v2_manifest_paths")
                .default
                .as_deref(),
            Some("true")
        );
        assert_eq!(
            find("storage.aws_region").value.as_deref(),
            Some("eu-west-1")
        );
        let key = find("storage.aws_secret_access_key");
        assert!(key.value.is_none() && key.hash.is_some());
        assert!(find("storage.aws_endpoint").host_specific);
        // The new-table options aren't storage options.
        assert!(!s.iter().any(|x| x.name.starts_with("storage.new_table")));
        assert!(s.iter().all(|x| x.scope == SCOPE_SERVER));
    }

    #[test]
    fn a_cloud_connection() {
        let c = cfg(
            "db://my-db",
            &[
                ("api_key", "sk-secret"),
                ("host_override", "https://lance.corp"),
            ],
        );
        let s = connection_settings(&c, &Place::Remote);
        let names: Vec<_> = s.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["host_override", "region"]);
        assert_eq!(s[1].value.as_deref(), Some("us-east-1"));
        assert!(s[0].host_specific);
        // The API key is a credential, not a setting.
        assert!(!s.iter().any(|x| x.value.as_deref() == Some("sk-secret")));
        assert_eq!(edition(&Place::Remote, true), "LanceDB Enterprise");
    }

    #[test]
    fn the_libraries() {
        let l = libraries();
        assert_eq!(l[0].name, "datafusion");
        assert_eq!(l[1].name, "lance");
        assert!(l.iter().all(|e| e
            .version
            .as_deref()
            .is_some_and(|v| v.split('.').count() == 3)));
    }

    #[test]
    fn a_tables_settings() {
        let config = [("lance.auto_cleanup.interval".to_string(), "20".to_string())]
            .into_iter()
            .collect();
        let s = table_settings("docs", &config, "2.0");
        assert_eq!(s[0].name, "docs/format");
        assert!(s[0].read_only);
        assert_eq!(s[1].name, "docs/lance.auto_cleanup.interval");
        assert_eq!(s[1].value.as_deref(), Some("20"));
        assert!(s.iter().all(|x| x.scope == SCOPE_DATABASE));
    }

    #[test]
    fn the_script_sets_and_unsets_each_tables_config() {
        let change = |scope: &str, name: &str, value: Option<&str>| SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        };
        let s = script(&SettingsChanges {
            database: Some("default".into()),
            settings: vec![
                change(
                    SCOPE_DATABASE,
                    "My T/lance.auto_cleanup.interval",
                    Some("20"),
                ),
                change(SCOPE_DATABASE, "My T/a'b", Some("x")),
                change(SCOPE_DATABASE, "My T/old", None),
                change(SCOPE_DATABASE, "docs/format", Some("2.1")),
                change(SCOPE_DATABASE, "nothing", Some("1")),
                change(SCOPE_SERVER, "storage.aws_region", Some("us-east-1")),
            ],
            extensions: vec![ExtensionChange::default()],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            [
                "ALTER TABLE \"My T\" SET CONFIG ('a''b' = 'x', 'lance.auto_cleanup.interval' = '20');",
                "ALTER TABLE \"My T\" UNSET CONFIG ('old');",
            ]
        );
        assert_eq!(s.warnings.len(), 4);
        assert!(s.warnings[0].contains("docs") && s.warnings[0].contains("2.1"));
        assert!(s.warnings[1].contains("nothing"));
        assert!(s.warnings[2].contains("storage.aws_region"));
        assert!(s.warnings[3].contains("DataFusion"));
        // Each statement is LanceDB SQL the console runs.
        for st in &s.statements {
            crate::stmt::parse(st).unwrap();
        }
    }
}
