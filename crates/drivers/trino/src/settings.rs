//! "Comparar configuración" (docs/config-compare.md) on Trino, Presto and
//! Starburst.
//!
//! The server's own configuration (`etc/config.properties`, `jvm.config`,
//! `etc/catalog/*.properties`) lives in files that SQL can't read. What
//! the engine does report, and what's compared:
//!
//! - **Session properties** (`SHOW SESSION`): every system property, and
//!   every catalog's (`hive.compression_codec`), with its value, default,
//!   type and description. Their defaults come from those files, so they
//!   show how the server is configured. The properties of the catalog asked
//!   (the connection's "database") come with scope `database`, without the
//!   catalog's prefix, so two catalogs with different names compare.
//! - **Catalogs** (`system.metadata.catalogs`) as extensions: their
//!   connector (and their state, on Trino, when it isn't `OPERATIONAL`).
//! - **Script:** `SET SESSION` / `RESET SESSION` (they last for the
//!   session: the warning says where they go to stay), `DROP CATALOG` for a
//!   catalog only the target has (dynamic catalogs, Trino and Starburst).
//!   A catalog to add needs its connector's properties (connection,
//!   credentials), which the engine never shows: a warning.

use crate::{info_name, lit, text, Flavor, TrinoSession};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Error, QueryOutcome, Result, SyncScript};
use serde_json::Value;
use std::collections::HashMap;

/// The distribution's name, shown as the edition.
fn edition(f: Flavor) -> Option<&'static str> {
    match f {
        Flavor::Trino => None,
        f => Some(info_name(f)),
    }
}

/// `SHOW SESSION`'s type as the contract's kind.
fn kind(ty: &str) -> Option<&'static str> {
    Some(match ty.to_ascii_lowercase().as_str() {
        "boolean" => "bool",
        "integer" | "bigint" | "smallint" | "tinyint" => "integer",
        "double" | "real" => "real",
        t if t.starts_with("varchar") => "string",
        _ => return None,
    })
}

/// A property that may hold a credential.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "secret",
        "token",
        "credential",
        "access_key",
        "private_key",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// A part of a property's name as `SET SESSION` takes it: bare when it's a
/// plain lower-case identifier, else in double quotes.
fn name_part(p: &str) -> String {
    let plain = p.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && p.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        p.to_string()
    } else {
        quote_ident(Quote::Double, p)
    }
}

/// A value for `SET SESSION`: booleans and numbers bare, the rest (data
/// sizes, durations, names) as a string literal.
fn value_sql(v: &str) -> String {
    let number = !v.is_empty()
        && v.parse::<f64>().is_ok()
        && v.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'));
    if number || matches!(v, "true" | "false") {
        v.to_string()
    } else {
        lit(v)
    }
}

type Row = HashMap<String, Option<String>>;

impl TrinoSession {
    /// A query's rows by column name (the columns of
    /// `system.metadata.catalogs` vary by engine and version).
    async fn named_rows(&mut self, sql: &str) -> Result<Vec<Row>> {
        let mut out = QueryOutcome::default();
        self.run(sql, 1_000_000, &mut out).await?;
        let Some(r) = out.results.pop() else {
            return Ok(Vec::new());
        };
        let names: Vec<String> = r
            .columns
            .iter()
            .map(|c| c.name.to_ascii_lowercase())
            .collect();
        Ok(r.rows
            .iter()
            .map(|row| {
                names
                    .iter()
                    .cloned()
                    .zip(row.iter().map(|v| match v {
                        Value::Null => None,
                        v => Some(text(v)),
                    }))
                    .collect()
            })
            .collect())
    }
}

fn get(r: &Row, col: &str) -> Option<String> {
    r.get(col).cloned().flatten()
}

/// What can't be read becomes a note; a lost connection is an error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if !e.is_query() && !matches!(e, Error::AuthFailed(_)) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {e}"));
    Ok(())
}

pub(crate) async fn read(s: &mut TrinoSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: edition(s.flavor).map(str::to_string),
        ..Default::default()
    };
    use dbine_driver::Session;
    let version = s.server_version().await?;
    out.version = version
        .strip_prefix(info_name(s.flavor))
        .unwrap_or(&version)
        .trim()
        .to_string();
    out.notes.push(
        "La configuración del servidor (etc/config.properties, jvm.config, \
         etc/catalog/*.properties) está en archivos que SQL no lee: se comparan las propiedades \
         de sesión, cuyos valores por defecto salen de esos archivos, y los catálogos."
            .into(),
    );
    let catalog = database.filter(|d| !d.is_empty()).map(str::to_string);

    match s.named_rows("SHOW SESSION").await {
        Ok(rows) => {
            for r in rows {
                let Some(full) = get(&r, "name") else {
                    continue;
                };
                let ty = get(&r, "type").unwrap_or_default();
                // `catalog.property` (a catalog's) or `property` (the system's).
                let (scope, name, category) = match full.split_once('.') {
                    Some((cat, prop)) if Some(cat) == catalog.as_deref() => (
                        SCOPE_DATABASE,
                        prop.to_string(),
                        format!("Session (catalog {cat})"),
                    ),
                    Some((cat, _)) => (
                        SCOPE_SERVER,
                        full.clone(),
                        format!("Session (catalog {cat})"),
                    ),
                    None => (SCOPE_SERVER, full.clone(), "Session (system)".into()),
                };
                let value = get(&r, "value");
                let default = get(&r, "default");
                let mut setting = Setting {
                    scope: scope.into(),
                    category: Some(category),
                    name,
                    kind: kind(&ty).map(str::to_string),
                    source: Some(
                        if value != default {
                            "session"
                        } else {
                            "default"
                        }
                        .into(),
                    ),
                    description: get(&r, "description").filter(|d| !d.is_empty()),
                    restart: Some(false),
                    // Set by this session (`SET SESSION`), not by the server.
                    host_specific: value != default,
                    value,
                    default,
                    ..Default::default()
                };
                if secret(&full) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer las propiedades de sesión (SHOW SESSION)",
        )?,
    }

    match s
        .named_rows("SELECT * FROM system.metadata.catalogs ORDER BY catalog_name")
        .await
    {
        Ok(rows) => {
            for r in rows {
                let Some(name) = get(&r, "catalog_name") else {
                    continue;
                };
                if name == "system" {
                    continue;
                }
                // Presto has only the connector's id.
                let connector = get(&r, "connector_name").or_else(|| get(&r, "connector_id"));
                let status = match (connector, get(&r, "state")) {
                    (Some(c), Some(st)) if st != "OPERATIONAL" => Some(format!("{c} ({st})")),
                    (c, _) => c,
                };
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version: None,
                    kind: "catalog".into(),
                    status,
                });
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los catálogos (system.metadata.catalogs)",
        )?,
    }
    Ok(out)
}

/// The statements that give a session of the target `changes`.
pub(crate) fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut any_setting = false;
    for c in &changes.settings {
        let parts: Vec<&str> = match c.scope.as_str() {
            SCOPE_SERVER => c.name.split('.').collect(),
            SCOPE_DATABASE => match changes.database.as_deref().filter(|d| !d.is_empty()) {
                Some(db) => vec![db, c.name.as_str()],
                None => {
                    out.warnings.push(format!(
                        "«{}» es del catálogo y no se indicó cuál: quedó afuera.",
                        c.name
                    ));
                    continue;
                }
            },
            other => {
                out.warnings.push(format!(
                    "«{}»: alcance «{other}» desconocido: quedó afuera.",
                    c.name
                ));
                continue;
            }
        };
        if parts.len() > 2 || parts.iter().any(|p| p.is_empty()) {
            out.warnings.push(format!(
                "«{}» no es un nombre de propiedad: quedó afuera.",
                c.name
            ));
            continue;
        }
        let name = parts
            .iter()
            .map(|p| name_part(p))
            .collect::<Vec<_>>()
            .join(".");
        out.statements.push(match &c.value {
            Some(v) => format!("SET SESSION {name} = {}", value_sql(v)),
            None => format!("RESET SESSION {name}"),
        });
        any_setting = true;
    }
    if any_setting {
        out.warnings.push(
            "SET SESSION cambia solo la sesión que corre el script. Para que quede en el \
             servidor, la propiedad va en etc/config.properties (las del sistema, con su nombre \
             de archivo: query_max_memory es query.max-memory), en \
             etc/catalog/<catálogo>.properties (las de un catálogo) o en un session property \
             manager (etc/session-property-config.properties), y se reinicia el servidor."
                .into(),
        );
    }
    for e in &changes.extensions {
        let name = &e.name;
        match e.action.as_str() {
            EXTENSION_INSTALL => out.warnings.push(format!(
                "Catálogo «{name}»: se crea con CREATE CATALOG {name} USING <conector> WITH (…) \
                 (catalog.management=dynamic) o con etc/catalog/{name}.properties; sus \
                 propiedades (conexión, credenciales) no se pueden leer: quedó afuera."
            )),
            EXTENSION_UPDATE => out.warnings.push(format!(
                "Catálogo «{name}»: su conector o sus propiedades se cambian en \
                 etc/catalog/{name}.properties (o borrándolo y creándolo de nuevo): quedó afuera."
            )),
            EXTENSION_REMOVE if flavor == Flavor::Presto => out.warnings.push(format!(
                "Catálogo «{name}»: Presto no tiene DROP CATALOG: borrá \
                 etc/catalog/{name}.properties y reiniciá el servidor."
            )),
            EXTENSION_REMOVE => {
                out.statements
                    .push(format!("DROP CATALOG {}", quote_ident(Quote::Double, name)));
                out.warnings.push(format!(
                    "DROP CATALOG {name} necesita catalog.management=dynamic; si no, borrá \
                     etc/catalog/{name}.properties y reiniciá el servidor."
                ));
            }
            other => out.warnings.push(format!(
                "Catálogo «{name}»: acción «{other}» desconocida: quedó afuera."
            )),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    fn ext(name: &str, action: &str) -> ExtensionChange {
        ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: "catalog".into(),
            version: None,
            action: action.into(),
        }
    }

    #[test]
    fn session_script() {
        let s = script(
            Flavor::Trino,
            &SettingsChanges {
                database: Some("hive".into()),
                settings: vec![
                    change(SCOPE_SERVER, "join_distribution_type", Some("BROADCAST")),
                    change(SCOPE_SERVER, "spill_enabled", Some("true")),
                    change(SCOPE_SERVER, "task_concurrency", Some("16")),
                    change(SCOPE_SERVER, "query_max_memory", Some("2GB")),
                    change(SCOPE_SERVER, "query_max_run_time", None),
                    change(SCOPE_SERVER, "iceberg.compression_codec", Some("it's")),
                    change(SCOPE_DATABASE, "parquet_use_column_names", Some("false")),
                    change(SCOPE_DATABASE, "orc_lazy_read_small_ranges", None),
                    change(SCOPE_SERVER, "a.b.c", Some("1")),
                ],
                extensions: vec![
                    ext("lake", EXTENSION_INSTALL),
                    ext("old", EXTENSION_REMOVE),
                    ext("pg", EXTENSION_UPDATE),
                ],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "SET SESSION join_distribution_type = 'BROADCAST'",
                "SET SESSION spill_enabled = true",
                "SET SESSION task_concurrency = 16",
                "SET SESSION query_max_memory = '2GB'",
                "RESET SESSION query_max_run_time",
                "SET SESSION iceberg.compression_codec = 'it''s'",
                "SET SESSION hive.parquet_use_column_names = false",
                "RESET SESSION hive.orc_lazy_read_small_ranges",
                "DROP CATALOG \"old\"",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("«a.b.c»")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("etc/config.properties")));
        assert!(s.warnings.iter().any(|w| w.contains("CREATE CATALOG lake")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("catalog.management=dynamic")));
        assert!(s.warnings.iter().any(|w| w.contains("Catálogo «pg»")));
    }

    #[test]
    fn presto_has_no_drop_catalog() {
        let s = script(
            Flavor::Presto,
            &SettingsChanges {
                database: None,
                settings: vec![change(SCOPE_DATABASE, "x", Some("1"))],
                extensions: vec![ext("old", EXTENSION_REMOVE)],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("Presto no tiene DROP CATALOG")));
        assert!(s.warnings.iter().any(|w| w.contains("no se indicó cuál")));
    }

    #[test]
    fn names_kinds_and_secrets() {
        assert_eq!(name_part("query_max_memory"), "query_max_memory");
        assert_eq!(name_part("My Catalog"), "\"My Catalog\"");
        assert_eq!(kind("boolean"), Some("bool"));
        assert_eq!(kind("bigint"), Some("integer"));
        assert_eq!(kind("varchar"), Some("string"));
        assert_eq!(kind("double"), Some("real"));
        assert!(secret("hive.s3_aws_secret_key"));
        assert!(!secret("join_distribution_type"));
        assert_eq!(edition(Flavor::Trino), None);
        assert_eq!(edition(Flavor::Starburst), Some("Starburst"));
    }
}
