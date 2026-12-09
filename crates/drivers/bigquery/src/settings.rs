//! "Comparar configuración" (docs/config-compare.md) on BigQuery: a
//! managed service with no version, configured per project and region and
//! per dataset.
//!
//! - **Project:** `` `region-…`.INFORMATION_SCHEMA.EFFECTIVE_PROJECT_OPTIONS ``
//!   (every option in force and the level it comes from: default,
//!   organization or project), else `PROJECT_OPTIONS` (only the project's
//!   own). Named as `ALTER PROJECT` names them: `region-us.default_time_zone`.
//!   The region is the connection's location, else the dataset's, else US.
//! - **Edition:** the reservations' (`INFORMATION_SCHEMA.RESERVATIONS`);
//!   none in the project: a note (on-demand, or another project's
//!   reservation).
//! - **Database** (a dataset, `datasets.get`): default table and partition
//!   expiration, collation, case-insensitive names, rounding mode, time
//!   travel window, storage billing model, KMS key and location.
//! - **Script:** `ALTER PROJECT SET OPTIONS` and `ALTER SCHEMA … SET OPTIONS`
//!   / `SET DEFAULT COLLATE`. No extensions: BigQuery installs none.

use crate::ddl::{ident, lit};
use crate::properties::ms_days;
use crate::BigQuerySession;
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value as Json;

/// What can't be read becomes a note; a lost connection is an error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if !e.is_query() && !matches!(e, Error::AuthFailed(_)) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {e}"));
    Ok(())
}

/// `region-us`, `region-southamerica-east1`.
fn region(location: &str) -> String {
    format!("region-{}", location.trim().to_ascii_lowercase())
}

/// `INFORMATION_SCHEMA`'s option type as the contract's kind.
fn kind(ty: &str) -> &'static str {
    match ty.to_ascii_uppercase().as_str() {
        "INT64" | "INTEGER" => "integer",
        "BOOL" | "BOOLEAN" => "bool",
        "FLOAT64" => "real",
        _ => "string",
    }
}

/// An option whose `ALTER PROJECT` value is a number (the timeouts), or a
/// boolean (`enable_…`).
fn option_kind(option: &str) -> &'static str {
    if option.ends_with("_ms") {
        "integer"
    } else if option.starts_with("enable_") {
        "bool"
    } else {
        "string"
    }
}

/// One `EFFECTIVE_PROJECT_OPTIONS` / `PROJECT_OPTIONS` row.
fn option(r: &crate::ddl::Row, region: &str, fallback_level: &str) -> Option<Setting> {
    let option = r.get("option_name")?;
    let mut s = Setting::server(format!("{region}.{option}"), r.get("option_value").cloned());
    s.category = Some("Project options".into());
    s.kind = Some(
        r.get("option_type")
            .map_or_else(|| option_kind(option), |t| kind(t))
            .into(),
    );
    s.unit = option.ends_with("_ms").then(|| "ms".into());
    s.description = r
        .get("option_description")
        .filter(|d| !d.is_empty())
        .cloned();
    let level = r
        .get("option_set_level")
        .map_or(fallback_level, String::as_str)
        .to_ascii_lowercase();
    s.source = Some(
        match level.as_str() {
            "default" => "default",
            l if l.starts_with("organization") => "organization",
            l if l.starts_with("project") => "project",
            l => l,
        }
        .into(),
    );
    if s.source.as_deref() == Some("default") {
        s.default = s.value.clone();
    }
    s.restart = Some(false);
    // The key's path names the project.
    s.host_specific = option == "default_kms_key_name";
    Some(s)
}

/// A dataset's settings (`datasets.get`), named as `ALTER SCHEMA … SET
/// OPTIONS` names them.
fn dataset(ds: &Json) -> Vec<Setting> {
    let s = |k: &str| ds.get(k).and_then(Json::as_str).map(str::to_string);
    let mut out = Vec::new();
    let mut add = |name: &str,
                   value: Option<String>,
                   default: Option<&str>,
                   kind: &str,
                   unit: Option<&str>| {
        let mut x = Setting::database(name, value.clone().or(default.map(str::to_string)));
        x.category = Some("Dataset".into());
        x.kind = Some(kind.into());
        x.unit = unit.map(str::to_string);
        x.default = default.map(str::to_string);
        x.source = Some(
            if value.is_some() {
                "dataset"
            } else {
                "default"
            }
            .into(),
        );
        x.restart = Some(false);
        out.push(x);
    };
    add(
        "default_table_expiration_days",
        s("defaultTableExpirationMs").and_then(|m| ms_days(&m)),
        None,
        "real",
        Some("d"),
    );
    add(
        "default_partition_expiration_days",
        s("defaultPartitionExpirationMs").and_then(|m| ms_days(&m)),
        None,
        "real",
        Some("d"),
    );
    add(
        "default_collation",
        s("defaultCollation").filter(|c| !c.is_empty()),
        None,
        "string",
        None,
    );
    add(
        "is_case_insensitive",
        ds.get("isCaseInsensitive")
            .and_then(Json::as_bool)
            .map(|b| b.to_string()),
        Some("false"),
        "bool",
        None,
    );
    add(
        "default_rounding_mode",
        s("defaultRoundingMode").filter(|m| m != "ROUNDING_MODE_UNSPECIFIED"),
        Some("ROUND_HALF_AWAY_FROM_ZERO"),
        "enum",
        None,
    );
    add(
        "max_time_travel_hours",
        s("maxTimeTravelHours"),
        Some("168"),
        "integer",
        Some("h"),
    );
    add(
        "storage_billing_model",
        s("storageBillingModel").filter(|m| m != "STORAGE_BILLING_MODEL_UNSPECIFIED"),
        Some("LOGICAL"),
        "enum",
        None,
    );
    add(
        "default_kms_key_name",
        ds.pointer("/defaultEncryptionConfiguration/kmsKeyName")
            .and_then(Json::as_str)
            .map(str::to_string),
        None,
        "string",
        None,
    );
    if let Some(k) = out.last_mut() {
        k.host_specific = true;
    }
    if let Some(location) = s("location") {
        let mut l = Setting::database("location", Some(location));
        l.category = Some("Dataset".into());
        l.kind = Some("string".into());
        l.source = Some("dataset".into());
        l.read_only = true;
        out.push(l);
    }
    out
}

pub(crate) async fn read(
    s: &mut BigQuerySession,
    database: Option<&str>,
) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        // A managed service: always the current release, no version.
        version: if s.api.emulator {
            "bigquery-emulator".into()
        } else {
            "Google BigQuery".into()
        },
        ..Default::default()
    };
    let mut location = s.api.location.clone().filter(|l| !l.trim().is_empty());

    if let Some(db) = database.filter(|d| !d.is_empty()) {
        match s.api.get(&["datasets", db], &[]).await {
            Ok(ds) => {
                if location.is_none() {
                    location = ds
                        .get("location")
                        .and_then(Json::as_str)
                        .map(str::to_string);
                }
                out.settings.extend(dataset(&ds));
            }
            Err(e) => note(
                &mut out,
                e,
                &format!("No se pudo leer la configuración del dataset «{db}»"),
            )?,
        }
    }
    let region = region(location.as_deref().unwrap_or("US"));

    let effective = format!(
        "SELECT option_name, option_description, option_type, option_value, option_set_level \
         FROM `{region}`.INFORMATION_SCHEMA.EFFECTIVE_PROJECT_OPTIONS"
    );
    match s.named_rows(&effective).await {
        Ok(rows) => out
            .settings
            .extend(rows.iter().filter_map(|r| option(r, &region, "default"))),
        Err(e) if e.is_query() => {
            let own = format!(
                "SELECT option_name, option_description, option_type, option_value \
                 FROM `{region}`.INFORMATION_SCHEMA.PROJECT_OPTIONS"
            );
            match s.named_rows(&own).await {
                Ok(rows) => {
                    out.settings
                        .extend(rows.iter().filter_map(|r| option(r, &region, "project")));
                    out.notes.push(format!(
                        "Solo se leyeron las opciones que el proyecto cambió en {region} \
                         (PROJECT_OPTIONS): EFFECTIVE_PROJECT_OPTIONS no respondió ({e})."
                    ));
                }
                Err(e2) => note(
                    &mut out,
                    e2,
                    &format!("No se pudieron leer las opciones del proyecto en {region}"),
                )?,
            }
        }
        Err(e) => return Err(e),
    }

    let reservations = format!(
        "SELECT DISTINCT edition FROM `{region}`.INFORMATION_SCHEMA.RESERVATIONS \
         WHERE edition IS NOT NULL"
    );
    match s.named_rows(&reservations).await {
        Ok(rows) => {
            let mut editions: Vec<String> = rows
                .iter()
                .filter_map(|r| r.get("edition").cloned())
                .collect();
            editions.sort();
            if editions.is_empty() {
                out.notes.push(format!(
                    "El proyecto no tiene reservas propias en {region}: la edición es la de \
                     on-demand o la de la reserva de otro proyecto que tenga asignada."
                ));
            } else {
                out.edition = Some(editions.join(", "));
            }
        }
        Err(e) => note(
            &mut out,
            e,
            &format!("No se pudo leer la edición (las reservas de {region})"),
        )?,
    }
    Ok(out)
}

/// A value for `SET OPTIONS` of the given kind: numbers and booleans bare,
/// the rest a string literal; `None` if it isn't one.
fn value_sql(kind: &str, v: &str) -> Option<String> {
    let v = v.trim();
    match kind {
        "integer" => v.parse::<i64>().ok().map(|n| n.to_string()),
        "real" => v
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .map(|_| v.to_string()),
        "bool" => match v.to_ascii_lowercase().as_str() {
            "true" => Some("TRUE".into()),
            "false" => Some("FALSE".into()),
            _ => None,
        },
        _ => Some(lit(v)),
    }
}

/// A project option's name as `ALTER PROJECT` takes it:
/// `region-<location>.<option>`.
fn project_option(name: &str) -> Option<(&str, &str)> {
    let (region, option) = name.split_once('.')?;
    let ok_region = region.starts_with("region-")
        && region.len() > 7
        && region
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let ok_option = !option.is_empty()
        && option
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    (ok_region && ok_option).then_some((region, option))
}

/// The statements that give the project and the dataset `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut project = Vec::new();
    let mut schema = Vec::new();
    let mut collate = None;
    for c in &changes.settings {
        let name = c.name.as_str();
        let value = c.value.as_deref();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                let Some((_, option)) = project_option(name) else {
                    out.warnings.push(format!(
                        "«{name}» no es una opción de proyecto (region-<ubicación>.<opción>): quedó afuera."
                    ));
                    continue;
                };
                match value {
                    None => project.push(format!("`{name}` = NULL")),
                    Some(v) => match value_sql(option_kind(option), v) {
                        Some(sql) => project.push(format!("`{name}` = {sql}")),
                        None => out.warnings.push(format!(
                            "«{name}» = «{v}» no es un valor válido: quedó afuera."
                        )),
                    },
                }
            }
            SCOPE_DATABASE => {
                if changes.database.as_deref().is_none_or(str::is_empty) {
                    out.warnings.push(format!(
                        "«{name}» es del dataset y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                }
                let (kind, reset) = match name {
                    "default_table_expiration_days" | "default_partition_expiration_days" => {
                        ("real", "NULL")
                    }
                    "is_case_insensitive" => ("bool", "FALSE"),
                    "default_rounding_mode" | "default_kms_key_name" => ("string", "NULL"),
                    "max_time_travel_hours" => ("integer", "168"),
                    "storage_billing_model" => ("string", "'LOGICAL'"),
                    "default_collation" => {
                        match value.map(str::trim).filter(|v| !v.is_empty()) {
                            Some(v) => collate = Some(lit(v)),
                            None => out.warnings.push(
                                "La intercalación predeterminada no se quita por SQL: vaciala en \
                                 Propiedades del dataset (datasets.patch): quedó afuera."
                                    .into(),
                            ),
                        }
                        continue;
                    }
                    "location" => {
                        out.warnings.push(
                            "La ubicación de un dataset se elige al crearlo y no cambia: quedó afuera."
                                .into(),
                        );
                        continue;
                    }
                    _ => {
                        out.warnings.push(format!(
                            "«{name}» no es una opción del dataset: quedó afuera."
                        ));
                        continue;
                    }
                };
                match value {
                    None => schema.push(format!("{name} = {reset}")),
                    Some(v) => match value_sql(kind, v) {
                        Some(sql) => schema.push(format!("{name} = {sql}")),
                        None => out.warnings.push(format!(
                            "«{name}» = «{v}» no es un valor válido: quedó afuera."
                        )),
                    },
                }
                if name == "storage_billing_model" {
                    out.warnings.push(
                        "El cambio del modelo de facturación del almacenamiento tarda 24 horas en \
                         aplicarse, y después hay que esperar 14 días para volver a cambiarlo."
                            .into(),
                    );
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !project.is_empty() {
        out.statements.push(format!(
            "ALTER PROJECT SET OPTIONS (\n  {}\n)",
            project.join(",\n  ")
        ));
        out.warnings.push(
            "ALTER PROJECT cambia el proyecto que corre el script y necesita el permiso \
             bigquery.config.update. El valor del proyecto gana sobre el de la organización, \
             que se cambia con ALTER ORGANIZATION SET OPTIONS."
                .into(),
        );
    }
    if let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) {
        if !schema.is_empty() {
            out.statements.push(format!(
                "ALTER SCHEMA {} SET OPTIONS (\n  {}\n)",
                ident(db),
                schema.join(",\n  ")
            ));
        }
        if let Some(c) = collate {
            out.statements.push(format!(
                "ALTER SCHEMA {} SET DEFAULT COLLATE {c}",
                ident(db)
            ));
            out.warnings.push(
                "La intercalación predeterminada vale para las tablas que se creen después.".into(),
            );
        }
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: BigQuery no instala extensiones: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;
    use serde_json::json;

    fn change(scope: &str, name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    #[test]
    fn project_and_dataset_script() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(
                    SCOPE_SERVER,
                    "region-us.default_time_zone",
                    Some("America/Argentina/Buenos_Aires"),
                ),
                change(
                    SCOPE_SERVER,
                    "region-us.default_query_job_timeout_ms",
                    Some("1800000"),
                ),
                change(
                    SCOPE_SERVER,
                    "region-us.enable_global_queries_execution",
                    Some("true"),
                ),
                change(SCOPE_SERVER, "region-us.default_kms_key_name", None),
                change(SCOPE_SERVER, "region-us.x`); DROP", Some("1")),
                change(
                    SCOPE_SERVER,
                    "region-us.default_batch_query_queue_timeout_ms",
                    Some("mucho"),
                ),
                change(SCOPE_DATABASE, "default_table_expiration_days", Some("3.5")),
                change(SCOPE_DATABASE, "default_partition_expiration_days", None),
                change(SCOPE_DATABASE, "is_case_insensitive", Some("true")),
                change(SCOPE_DATABASE, "max_time_travel_hours", None),
                change(SCOPE_DATABASE, "storage_billing_model", Some("PHYSICAL")),
                change(
                    SCOPE_DATABASE,
                    "default_rounding_mode",
                    Some("ROUND_HALF_EVEN"),
                ),
                change(SCOPE_DATABASE, "default_collation", Some("und:ci")),
                change(SCOPE_DATABASE, "location", Some("EU")),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER PROJECT SET OPTIONS (\n  \
                 `region-us.default_time_zone` = 'America/Argentina/Buenos_Aires',\n  \
                 `region-us.default_query_job_timeout_ms` = 1800000,\n  \
                 `region-us.enable_global_queries_execution` = TRUE,\n  \
                 `region-us.default_kms_key_name` = NULL\n)",
                "ALTER SCHEMA `ventas` SET OPTIONS (\n  \
                 default_table_expiration_days = 3.5,\n  \
                 default_partition_expiration_days = NULL,\n  \
                 is_case_insensitive = TRUE,\n  \
                 max_time_travel_hours = 168,\n  \
                 storage_billing_model = 'PHYSICAL',\n  \
                 default_rounding_mode = 'ROUND_HALF_EVEN'\n)",
                "ALTER SCHEMA `ventas` SET DEFAULT COLLATE 'und:ci'",
            ]
        );
        let has = |needle: &str| {
            assert!(
                s.warnings.iter().any(|w| w.contains(needle)),
                "{needle}: {:#?}",
                s.warnings
            )
        };
        has("«region-us.x`); DROP» no es una opción de proyecto");
        has("«mucho» no es un valor válido");
        has("bigquery.config.update");
        has("14 días");
        has("La ubicación de un dataset");
    }

    #[test]
    fn option_and_dataset_rows() {
        let row: crate::ddl::Row = [
            ("option_name", "default_query_job_timeout_ms"),
            ("option_type", "INT64"),
            ("option_value", "1800000"),
            ("option_set_level", "ORGANIZATION"),
            ("option_description", "The default query timeout."),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let o = option(&row, "region-us", "default").unwrap();
        assert_eq!(o.name, "region-us.default_query_job_timeout_ms");
        assert_eq!(o.kind.as_deref(), Some("integer"));
        assert_eq!(o.unit.as_deref(), Some("ms"));
        assert_eq!(o.source.as_deref(), Some("organization"));
        assert_eq!(o.default, None);

        let got = dataset(&json!({
            "location": "US",
            "defaultTableExpirationMs": "259200000",
            "maxTimeTravelHours": "72",
            "isCaseInsensitive": true,
            "defaultEncryptionConfiguration": { "kmsKeyName": "projects/p/keys/k" },
        }));
        let get = |n: &str| got.iter().find(|x| x.name == n).unwrap();
        assert_eq!(
            get("default_table_expiration_days").value.as_deref(),
            Some("3")
        );
        assert_eq!(
            get("default_table_expiration_days").unit.as_deref(),
            Some("d")
        );
        assert_eq!(
            get("max_time_travel_hours").source.as_deref(),
            Some("dataset")
        );
        assert_eq!(
            get("storage_billing_model").value.as_deref(),
            Some("LOGICAL")
        );
        assert_eq!(
            get("storage_billing_model").source.as_deref(),
            Some("default")
        );
        assert_eq!(get("is_case_insensitive").value.as_deref(), Some("true"));
        assert!(get("default_kms_key_name").host_specific);
        assert!(get("location").read_only);
        assert!(got.iter().all(|x| x.scope == SCOPE_DATABASE));
    }
}
