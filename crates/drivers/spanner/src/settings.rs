//! "Comparar configuración" (docs/config-compare.md) on Cloud Spanner.
//!
//! - **Server:** the instance, from the instance admin API: its
//!   configuration (regional or multi-region), edition, compute (nodes or
//!   processing units, or the autoscaler's limits and targets), default
//!   backup schedule type and instance type.
//! - **Database:** its options (`INFORMATION_SCHEMA.DATABASE_OPTIONS`, or
//!   the `ALTER DATABASE … SET OPTIONS` of its DDL when it isn't the
//!   session's), with Spanner's defaults for the ones never set, and what
//!   the database resource says: the effective retention and leader, drop
//!   protection, dialect and encryption key.
//! - **Script:** `ALTER DATABASE … SET OPTIONS (…)` (`NULL`: back to
//!   Spanner's default). The instance and drop protection aren't SQL: their
//!   `gcloud` commands go in the warnings.
//!
//! Spanner has no version number and no extensions; the edition is the
//! instance's (Standard, Enterprise, Enterprise Plus).

use crate::properties::{ddl_options, option_value, OPTIONS};
use crate::{bq, SpannerSession, API};
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::Value as Json;
use std::collections::BTreeMap;

/// The instance's settings: name, JSON pointer in the instance resource,
/// kind, and the `gcloud spanner instances update` flag that changes it.
const INSTANCE: &[(&str, &str, &str, Option<&str>)] = &[
    ("config", "/config", "string", None),
    ("edition", "/edition", "enum", Some("--edition")),
    ("instance_type", "/instanceType", "enum", None),
    ("node_count", "/nodeCount", "integer", Some("--nodes")),
    (
        "processing_units",
        "/processingUnits",
        "integer",
        Some("--processing-units"),
    ),
    (
        "autoscaling.min_nodes",
        "/autoscalingConfig/autoscalingLimits/minNodes",
        "integer",
        Some("--autoscaling-min-nodes"),
    ),
    (
        "autoscaling.max_nodes",
        "/autoscalingConfig/autoscalingLimits/maxNodes",
        "integer",
        Some("--autoscaling-max-nodes"),
    ),
    (
        "autoscaling.min_processing_units",
        "/autoscalingConfig/autoscalingLimits/minProcessingUnits",
        "integer",
        Some("--autoscaling-min-processing-units"),
    ),
    (
        "autoscaling.max_processing_units",
        "/autoscalingConfig/autoscalingLimits/maxProcessingUnits",
        "integer",
        Some("--autoscaling-max-processing-units"),
    ),
    (
        "autoscaling.high_priority_cpu_utilization_percent",
        "/autoscalingConfig/autoscalingTargets/highPriorityCpuUtilizationPercent",
        "integer",
        Some("--autoscaling-high-priority-cpu-target"),
    ),
    (
        "autoscaling.storage_utilization_percent",
        "/autoscalingConfig/autoscalingTargets/storageUtilizationPercent",
        "integer",
        Some("--autoscaling-storage-target"),
    ),
    (
        "default_backup_schedule_type",
        "/defaultBackupScheduleType",
        "enum",
        Some("--default-backup-schedule-type"),
    ),
];

/// Spanner's default for an option never set, where it has a fixed one.
fn option_default(name: &str) -> Option<&'static str> {
    match name {
        "version_retention_period" => Some("1h"),
        "default_time_zone" => Some("America/Los_Angeles"),
        _ => None,
    }
}

fn option_kind(name: &str) -> &'static str {
    match name {
        "optimizer_version" => "integer",
        "default_sequence_kind" | "database_dialect" => "enum",
        _ => "string",
    }
}

/// A JSON scalar as text (`nodeCount` is a number, the rest strings).
fn text(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// The instance resource as settings.
fn instance_settings(inst: &Json) -> Vec<Setting> {
    INSTANCE
        .iter()
        .filter_map(|(name, pointer, kind, _)| {
            let mut value = inst.pointer(pointer).and_then(text)?;
            if *name == "config" {
                value = value.rsplit('/').next().unwrap_or(&value).to_string();
            }
            Some(Setting {
                category: Some(
                    if name.starts_with("autoscaling.") {
                        "autoscaling"
                    } else {
                        "instance"
                    }
                    .into(),
                ),
                kind: Some((*kind).into()),
                restart: Some(false),
                // Another configuration is an instance move, not a setting.
                read_only: *name == "config",
                ..Setting::server(*name, Some(value))
            })
        })
        .collect()
}

/// The database's options (`name → value` as set) and its resource as
/// settings of the database.
fn database_settings(set: &BTreeMap<String, String>, db: &Json) -> Vec<Setting> {
    let resource = |k: &str| db.get(k).and_then(Json::as_str).map(str::to_string);
    let mut names: Vec<String> = OPTIONS.iter().map(|o| o.to_string()).collect();
    for k in set.keys() {
        if !names.contains(k) {
            names.push(k.clone());
        }
    }
    let mut out: Vec<Setting> = names
        .into_iter()
        .map(|name| {
            let own = set.get(&name).cloned();
            // The resource's figures are the ones in effect.
            let effective = match name.as_str() {
                "version_retention_period" => resource("versionRetentionPeriod"),
                "default_leader" => resource("defaultLeader"),
                _ => None,
            };
            let default = option_default(&name);
            Setting {
                category: Some("database options".into()),
                kind: Some(option_kind(&name).into()),
                source: Some(
                    if own.is_some() {
                        "ALTER DATABASE"
                    } else {
                        "default"
                    }
                    .into(),
                ),
                default: default.map(str::to_string),
                restart: Some(false),
                read_only: name == "database_dialect",
                ..Setting::database(
                    name.clone(),
                    own.or(effective).or(default.map(str::to_string)),
                )
            }
        })
        .collect();
    if !out.iter().any(|s| s.name == "database_dialect") {
        out.push(Setting {
            category: Some("database".into()),
            kind: Some("enum".into()),
            read_only: true,
            ..Setting::database(
                "database_dialect",
                Some(resource("databaseDialect").unwrap_or_else(|| "GOOGLE_STANDARD_SQL".into())),
            )
        });
    }
    out.push(Setting {
        category: Some("database".into()),
        kind: Some("bool".into()),
        restart: Some(false),
        ..Setting::database(
            "enable_drop_protection",
            Some(
                (db.get("enableDropProtection").and_then(Json::as_bool) == Some(true)).to_string(),
            ),
        )
    });
    out.push(Setting {
        category: Some("database".into()),
        kind: Some("string".into()),
        // Chosen when the database is created (or restored).
        read_only: true,
        ..Setting::database(
            "kms_key_name",
            db.pointer("/encryptionConfig/kmsKeyName").and_then(text),
        )
    });
    out
}

impl SpannerSession {
    pub(crate) async fn server_settings_impl(
        &mut self,
        database: Option<&str>,
    ) -> Result<ServerSettings> {
        let emulated = !self.api.base.starts_with(API);
        let mut out = ServerSettings::default();
        match self.api.get(&self.instance).await {
            Ok(inst) => {
                out.edition = Some(match inst.get("edition").and_then(Json::as_str) {
                    Some(e) => e.to_string(),
                    None if emulated => "emulador".into(),
                    None => "Cloud Spanner".into(),
                });
                out.settings = instance_settings(&inst);
            }
            Err(Error::Query(e)) => out.notes.push(format!("No se pudo leer la instancia: {e}")),
            Err(e) => return Err(e),
        }
        let Some(db) = database.filter(|d| !d.is_empty()) else {
            return Ok(out);
        };
        let path = format!("{}/databases/{db}", self.instance);
        let resource = match self.api.get(&path).await {
            Ok(r) => r,
            Err(Error::Query(e)) => {
                out.notes
                    .push(format!("No se pudo leer la base «{db}»: {e}"));
                Json::Null
            }
            Err(e) => return Err(e),
        };
        // Its options: the catalog when it's the session's database, its
        // DDL otherwise.
        let set = if path == self.database {
            match self
                .text_rows(
                    "SELECT OPTION_NAME, OPTION_VALUE FROM INFORMATION_SCHEMA.DATABASE_OPTIONS",
                    &[],
                )
                .await
            {
                Ok(rows) => Some(
                    rows.into_iter()
                        .filter_map(|r| {
                            let mut r = r.into_iter();
                            Some((r.next()??.to_ascii_lowercase(), r.next()??))
                        })
                        .collect::<BTreeMap<_, _>>(),
                ),
                Err(Error::Query(e)) => {
                    tracing::debug!("spanner: DATABASE_OPTIONS unreadable: {e}");
                    None
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let set = match set {
            Some(s) => s,
            None => match self.api.get(&format!("{path}/ddl")).await {
                Ok(ddl) => {
                    let statements: Vec<String> = ddl
                        .get("statements")
                        .and_then(Json::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect();
                    ddl_options(&statements)
                }
                Err(Error::Query(e)) => {
                    out.notes.push(format!(
                        "No se pudieron leer las opciones de la base «{db}»: {e}"
                    ));
                    return Ok(out);
                }
                Err(e) => return Err(e),
            },
        };
        out.settings.extend(database_settings(&set, &resource));
        Ok(out)
    }
}

/// An option's value as GoogleSQL: the known options checked (as
/// "Propiedades" does), a newer one as a string literal.
fn value_sql(name: &str, value: Option<&str>) -> Result<String> {
    match value {
        None => Ok("NULL".into()),
        Some(v) if OPTIONS.contains(&name) => option_value(name, v),
        Some(v) => Ok(lit(v)),
    }
}

/// A GoogleSQL string literal: a backslash before `\` and `'`, and line
/// breaks and tabs as escapes. GoogleSQL takes no doubled `''`, and both it
/// and Spanner's splitter ([`crate::script::dialect`]) read `\'` as an
/// escaped quote, so a value from another server can't close the string.
fn lit(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('\'');
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// An option's name: a GoogleSQL identifier (letters, digits and `_`, not
/// starting with a digit). The name comes from another server or a
/// snapshot and is written bare.
fn option_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A word for a POSIX shell: bare when it's only characters no shell treats
/// specially, otherwise in single quotes (a `'` written as `'\''`). The
/// values come from another server or a snapshot, and the user may paste
/// the `gcloud` command into a terminal.
fn sh_quote(v: &str) -> String {
    if !v.is_empty()
        && v.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '@' | '+' | ':' | ',' | '.' | '/' | '_' | '-')
        })
    {
        return v.to_string();
    }
    format!("'{}'", v.replace('\'', r"'\''"))
}

/// A `gcloud` flag: `--` and then letters, digits, `-` and `_`, starting
/// with a letter.
fn flag_name(flag: &str) -> bool {
    flag.strip_prefix("--").is_some_and(|f| {
        f.starts_with(|c: char| c.is_ascii_alphabetic())
            && f.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    })
}

pub(crate) fn script(changes: &SettingsChanges) -> SyncScript {
    let mut out = SyncScript::default();
    let mut options = Vec::new();
    let db = changes.database.as_deref().filter(|d| !d.is_empty());
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                let flag = INSTANCE
                    .iter()
                    .find(|(n, ..)| *n == name)
                    .and_then(|(.., f)| *f);
                match (flag, c.value.as_deref()) {
                    (Some(flag), Some(v)) if flag_name(flag) => out.warnings.push(format!(
                        "«{name}» es de la instancia y no se cambia por SQL: gcloud spanner \
                         instances update INSTANCIA {flag}={}",
                        sh_quote(v)
                    )),
                    _ => out.warnings.push(format!(
                        "«{name}» es de la instancia y no se cambia por SQL: quedó afuera."
                    )),
                }
            }
            SCOPE_DATABASE => {
                let Some(db) = db else {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                if name == "enable_drop_protection" {
                    let on = c.value.as_deref() == Some("true");
                    // A Spanner database id starts with a letter: anything
                    // else (`--flag=…`) would reach gcloud as a flag.
                    let arg = if db.starts_with(|c: char| c.is_ascii_alphabetic()) {
                        sh_quote(db)
                    } else {
                        "BASE".into()
                    };
                    out.warnings.push(format!(
                        "La protección contra borrado no se cambia por SQL: gcloud spanner \
                         databases update {arg} --instance=INSTANCIA --{}enable-drop-protection",
                        if on { "" } else { "no-" }
                    ));
                    continue;
                }
                if matches!(name, "database_dialect" | "kms_key_name") {
                    out.warnings
                        .push(format!("«{name}» se fija al crear la base: quedó afuera."));
                    continue;
                }
                if !option_name(name) {
                    out.warnings.push(format!(
                        "«{name}» no es un nombre de opción válido: quedó afuera."
                    ));
                    continue;
                }
                match value_sql(name, c.value.as_deref()) {
                    Ok(v) => options.push(format!("{name} = {v}")),
                    Err(e) => out.warnings.push(format!("{e}: quedó afuera.")),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if let (Some(db), false) = (db, options.is_empty()) {
        out.statements.push(format!(
            "ALTER DATABASE {} SET OPTIONS ({})",
            bq(db),
            options.join(", ")
        ));
        out.warnings.push(
            "ALTER DATABASE … SET OPTIONS es de las bases GoogleSQL; en una base con dialecto \
             PostgreSQL se escribe ALTER DATABASE … SET spanner.<opción> = …"
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Spanner no tiene extensiones: «{}» quedó afuera.",
            e.name
        ));
    }
    out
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
    fn options_and_gcloud_script() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(SCOPE_DATABASE, "version_retention_period", Some("3d")),
                change(SCOPE_DATABASE, "optimizer_version", Some("7")),
                change(SCOPE_DATABASE, "default_leader", None),
                change(SCOPE_DATABASE, "default_time_zone", Some("bad zone!")),
                change(SCOPE_DATABASE, "read_lease_regions", Some("us-east1")),
                change(SCOPE_DATABASE, "enable_drop_protection", Some("true")),
                change(SCOPE_DATABASE, "database_dialect", Some("POSTGRESQL")),
                change(SCOPE_SERVER, "node_count", Some("3")),
                change(SCOPE_SERVER, "config", Some("nam3")),
            ],
            extensions: vec![],
        });
        assert_eq!(
            s.statements,
            vec![
                "ALTER DATABASE `ventas` SET OPTIONS (version_retention_period = '3d', \
                 optimizer_version = 7, default_leader = NULL, read_lease_regions = 'us-east1')"
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("default_time_zone"), "{w}");
        assert!(w.contains("gcloud spanner instances update INSTANCIA --nodes=3"));
        assert!(w.contains("databases update ventas --instance=INSTANCIA --enable-drop-protection"));
        assert!(w.contains("«config»"));
        assert!(w.contains("«database_dialect»"));
    }

    #[test]
    fn an_unknown_option_is_a_googlesql_string() {
        // GoogleSQL (and Spanner's splitter) read `\'` as an escaped quote
        // and take no doubled `''`: a backslash goes before `\` and `'`.
        let one = |v: &str| {
            script(&SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![change(SCOPE_DATABASE, "read_lease_regions", Some(v))],
                extensions: vec![],
            })
            .statements
        };
        assert_eq!(
            one("it's"),
            vec!["ALTER DATABASE `ventas` SET OPTIONS (read_lease_regions = 'it\\'s')"]
        );
        assert_eq!(
            one("x\\'; DROP TABLE t; --"),
            vec![
                "ALTER DATABASE `ventas` SET OPTIONS \
                 (read_lease_regions = 'x\\\\\\'; DROP TABLE t; --')"
            ]
        );
        assert_eq!(
            one("x\\"),
            vec!["ALTER DATABASE `ventas` SET OPTIONS (read_lease_regions = 'x\\\\')"]
        );
        assert_eq!(
            one("a\nb"),
            vec!["ALTER DATABASE `ventas` SET OPTIONS (read_lease_regions = 'a\\nb')"]
        );
    }

    #[test]
    fn an_option_name_is_checked() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(SCOPE_DATABASE, "x = 1); DROP TABLE t; --", Some("1")),
                change(SCOPE_DATABASE, "read_lease_regions--", Some("1")),
                change(SCOPE_DATABASE, "", Some("1")),
                change(SCOPE_DATABASE, "new_option_2", Some("v")),
            ],
            extensions: vec![],
        });
        assert_eq!(
            s.statements,
            vec!["ALTER DATABASE `ventas` SET OPTIONS (new_option_2 = 'v')"]
        );
        let w = s.warnings.join("\n");
        assert!(
            w.contains("«x = 1); DROP TABLE t; --» no es un nombre de opción válido"),
            "{w}"
        );
        assert!(w.contains("«read_lease_regions--» no es un nombre de opción válido"));
        assert!(w.contains("«» no es un nombre de opción válido"));
    }

    #[test]
    fn gcloud_commands_quote_their_values() {
        let s = script(&SettingsChanges {
            database: Some("ventas; rm -rf ~".into()),
            settings: vec![
                change(SCOPE_SERVER, "node_count", Some("3; touch /tmp/p")),
                change(SCOPE_SERVER, "edition", Some("$(id)")),
                change(SCOPE_SERVER, "processing_units", Some("it's")),
                change(SCOPE_SERVER, "autoscaling.max_nodes", Some("10")),
                change(SCOPE_DATABASE, "enable_drop_protection", Some("true")),
            ],
            extensions: vec![],
        });
        let w = s.warnings.join("\n");
        assert!(w.contains("INSTANCIA --nodes='3; touch /tmp/p'"), "{w}");
        assert!(w.contains("INSTANCIA --edition='$(id)'"), "{w}");
        assert!(w.contains(r"INSTANCIA --processing-units='it'\''s'"), "{w}");
        assert!(w.contains("INSTANCIA --autoscaling-max-nodes=10"), "{w}");
        assert!(
            w.contains("databases update 'ventas; rm -rf ~' --instance=INSTANCIA"),
            "{w}"
        );
        // A name that starts like a flag isn't written as the database.
        let s = script(&SettingsChanges {
            database: Some("--impersonate-service-account=x".into()),
            settings: vec![change(SCOPE_DATABASE, "enable_drop_protection", None)],
            extensions: vec![],
        });
        let w = s.warnings.join("\n");
        assert!(
            w.contains("databases update BASE --instance=INSTANCIA --no-enable-drop-protection"),
            "{w}"
        );
        assert!(!w.contains("impersonate"), "{w}");
    }

    #[test]
    fn shell_words() {
        assert_eq!(sh_quote("3"), "3");
        assert_eq!(sh_quote("ENTERPRISE_PLUS"), "ENTERPRISE_PLUS");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("$(id)"), "'$(id)'");
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
        assert!(flag_name("--nodes") && flag_name("--autoscaling-high-priority-cpu-target"));
        for bad in [
            "nodes", "--", "---x", "--1x", "--a=b", "--a b", "--a;b", "-x",
        ] {
            assert!(!flag_name(bad), "{bad}");
        }
    }

    #[test]
    fn reads_the_instance_and_the_database() {
        let inst = json!({
            "name": "projects/p/instances/i1",
            "config": "projects/p/instanceConfigs/regional-us-east1",
            "nodeCount": 1, "processingUnits": 1000, "edition": "ENTERPRISE",
            "autoscalingConfig": {"autoscalingLimits": {"minNodes": 1, "maxNodes": 3},
                                  "autoscalingTargets": {"highPriorityCpuUtilizationPercent": 65}},
        });
        let got = instance_settings(&inst);
        let get = |n: &str| got.iter().find(|s| s.name == n).cloned().unwrap();
        assert_eq!(get("config").value.as_deref(), Some("regional-us-east1"));
        assert!(get("config").read_only);
        assert_eq!(get("node_count").value.as_deref(), Some("1"));
        assert_eq!(get("autoscaling.max_nodes").value.as_deref(), Some("3"));
        assert!(!got
            .iter()
            .any(|s| s.name == "autoscaling.storage_utilization_percent"));

        let set = BTreeMap::from([("default_time_zone".to_string(), "Europe/Madrid".to_string())]);
        let db = json!({"databaseDialect": "GOOGLE_STANDARD_SQL", "versionRetentionPeriod": "1h",
                        "enableDropProtection": true});
        let got = database_settings(&set, &db);
        let get = |n: &str| got.iter().find(|s| s.name == n).cloned().unwrap();
        assert_eq!(
            get("default_time_zone").value.as_deref(),
            Some("Europe/Madrid")
        );
        assert_eq!(
            get("default_time_zone").source.as_deref(),
            Some("ALTER DATABASE")
        );
        assert_eq!(get("version_retention_period").value.as_deref(), Some("1h"));
        assert_eq!(
            get("version_retention_period").source.as_deref(),
            Some("default")
        );
        assert_eq!(get("optimizer_version").value, None);
        assert_eq!(get("enable_drop_protection").value.as_deref(), Some("true"));
        assert!(get("database_dialect").read_only);
        assert!(got.iter().all(|s| s.scope == SCOPE_DATABASE));
    }
}
