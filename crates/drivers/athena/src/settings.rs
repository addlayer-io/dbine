//! "Comparar configuración" (docs/config-compare.md) on Amazon Athena, a
//! managed service whose configuration is the workgroup's.
//!
//! - **Workgroup** (`GetWorkGroup`): state, enforcement, results location
//!   and encryption, bytes-scanned cutoff, requester pays, CloudWatch
//!   metrics, engine version, managed results and, for Spark workgroups,
//!   the DPU sizes and Spark properties, as `workgroup.*`. The version is the
//!   engine version in force ("Athena engine version 3"); the edition, the
//!   workgroup's engine (SQL or Apache Spark).
//! - **Data catalogs** (`ListDataCatalogs`) as extensions, with their type
//!   (Glue, Lambda connector, Hive, federated).
//! - **Database** (`GetDatabase`): its parameters (`DBPROPERTIES`).
//! - **Script:** `ALTER DATABASE … SET DBPROPERTIES`. A workgroup changes
//!   only through the API: a warning with the `aws athena update-work-group`
//!   command. Athena has no session or server settings in SQL.

use crate::ddl::{lit, q};
use crate::{err, AthenaSession};
use aws_sdk_athena::types::WorkGroup;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{json, Map, Value as Json};

/// What can't be read becomes a note; a lost connection is an error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if !e.is_query() && !matches!(e, Error::AuthFailed(_)) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {e}"));
    Ok(())
}

/// A key whose value may hold a credential.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "secret",
        "token",
        "credential",
        "private_key",
        "privatekey",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// A key whose value names this account's own places (a bucket, a key,
/// a role).
fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "location", "path", "uri", "url", "bucket", "kms", "role", "arn", "owner", "account",
        "endpoint", "host",
    ]
    .iter()
    .any(|w| {
        n.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|p| p == *w)
    }) || n.ends_with("kms_key")
        || n.ends_with("output_location")
}

/// The workgroup's settings, as `workgroup.*`.
fn workgroup(w: &WorkGroup) -> Vec<Setting> {
    let mut out = Vec::new();
    let mut add = |name: &str, value: Option<String>, kind: &str, unit: Option<&str>| {
        let Some(value) = value else {
            return;
        };
        let mut s = Setting::server(format!("workgroup.{name}"), Some(value));
        s.category = Some(
            if name.starts_with("engine.") || name.starts_with("spark.") {
                "Workgroup (Apache Spark)"
            } else {
                "Workgroup"
            }
            .into(),
        );
        s.kind = Some(kind.into());
        s.unit = unit.map(str::to_string);
        s.source = Some("workgroup".into());
        s.restart = Some(false);
        s.host_specific = name == "name" || host_specific(name);
        if secret(name) {
            s.seal();
        }
        out.push(s);
    };
    add("name", Some(w.name().to_string()), "string", None);
    add(
        "state",
        w.state().map(|s| s.as_str().to_string()),
        "enum",
        None,
    );
    let Some(c) = w.configuration() else {
        return out;
    };
    let b = |v: Option<bool>| v.map(|b| b.to_string());
    add(
        "enforce_work_group_configuration",
        b(c.enforce_work_group_configuration()),
        "bool",
        None,
    );
    add(
        "publish_cloud_watch_metrics_enabled",
        b(c.publish_cloud_watch_metrics_enabled()),
        "bool",
        None,
    );
    add(
        "bytes_scanned_cutoff_per_query",
        c.bytes_scanned_cutoff_per_query().map(|n| n.to_string()),
        "integer",
        Some("B"),
    );
    add(
        "requester_pays_enabled",
        b(c.requester_pays_enabled()),
        "bool",
        None,
    );
    add(
        "engine_version",
        c.engine_version()
            .and_then(|e| e.selected_engine_version())
            .map(str::to_string),
        "enum",
        None,
    );
    if let Some(r) = c.result_configuration() {
        add(
            "output_location",
            r.output_location().map(str::to_string),
            "string",
            None,
        );
        if let Some(e) = r.encryption_configuration() {
            add(
                "encryption_option",
                Some(e.encryption_option().as_str().to_string()),
                "enum",
                None,
            );
            add("kms_key", e.kms_key().map(str::to_string), "string", None);
        }
        add(
            "expected_bucket_owner",
            r.expected_bucket_owner().map(str::to_string),
            "string",
            None,
        );
        add(
            "s3_acl_option",
            r.acl_configuration()
                .map(|a| a.s3_acl_option().as_str().to_string()),
            "enum",
            None,
        );
    }
    add(
        "managed_query_results_enabled",
        c.managed_query_results_configuration()
            .map(|m| m.enabled().to_string()),
        "bool",
        None,
    );
    add(
        "additional_configuration",
        c.additional_configuration().map(str::to_string),
        "string",
        None,
    );
    add(
        "execution_role",
        c.execution_role().map(str::to_string),
        "string",
        None,
    );
    add(
        "customer_content_kms_key",
        c.customer_content_encryption_configuration()
            .map(|k| k.kms_key().to_string()),
        "string",
        None,
    );
    add(
        "enable_minimum_encryption_configuration",
        b(c.enable_minimum_encryption_configuration()),
        "bool",
        None,
    );
    if let Some(e) = c.engine_configuration() {
        let n = |v: Option<i32>| v.map(|n| n.to_string());
        add(
            "engine.max_concurrent_dpus",
            Some(e.max_concurrent_dpus().to_string()),
            "integer",
            None,
        );
        add(
            "engine.coordinator_dpu_size",
            n(e.coordinator_dpu_size()),
            "integer",
            None,
        );
        add(
            "engine.default_executor_dpu_size",
            n(e.default_executor_dpu_size()),
            "integer",
            None,
        );
        let mut props: Vec<_> = e
            .spark_properties()
            .map(|p| p.iter().collect())
            .unwrap_or_default();
        props.sort();
        for (k, v) in props {
            add(&format!("spark.{k}"), Some(v.clone()), "string", None);
        }
    }
    out
}

pub(crate) async fn read(s: &mut AthenaSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    match s
        .client
        .get_work_group()
        .work_group(&s.workgroup)
        .send()
        .await
        .map_err(err)
    {
        Ok(resp) => {
            if let Some(w) = resp.work_group() {
                let effective = w
                    .configuration()
                    .and_then(|c| c.engine_version())
                    .and_then(|e| e.effective_engine_version())
                    .filter(|v| !v.is_empty());
                if let Some(v) = effective {
                    out.version = v.to_string();
                    out.edition = Some(if v.to_ascii_lowercase().contains("spark") {
                        "Apache Spark".into()
                    } else {
                        "Athena SQL".into()
                    });
                }
                out.settings.extend(workgroup(w));
            }
        }
        Err(e) => note(
            &mut out,
            e,
            &format!(
                "No se pudo leer el workgroup «{}» (hace falta athena:GetWorkGroup)",
                s.workgroup
            ),
        )?,
    }
    if out.version.is_empty() {
        out.version = "Amazon Athena".into();
        out.notes
            .push("La versión del motor sale del workgroup, que no se pudo leer.".into());
    }

    let mut token: Option<String> = None;
    loop {
        let resp = s
            .client
            .list_data_catalogs()
            .set_next_token(token.take())
            .send()
            .await
            .map_err(err);
        match resp {
            Ok(r) => {
                for c in r.data_catalogs_summary() {
                    let Some(name) = c.catalog_name() else {
                        continue;
                    };
                    let mut status = c.r#type().map(|t| t.as_str().to_string());
                    if let Some(st) = c.status().map(|s| s.as_str()) {
                        if !st.is_empty() && st != "CREATE_COMPLETE" {
                            status = Some(match status {
                                Some(t) => format!("{t} ({st})"),
                                None => st.to_string(),
                            });
                        }
                    }
                    out.extensions.push(Extension {
                        scope: SCOPE_SERVER.into(),
                        name: name.to_string(),
                        version: None,
                        kind: "data catalog".into(),
                        status,
                    });
                }
                match r.next_token().filter(|t| !t.is_empty()) {
                    Some(t) => token = Some(t.to_string()),
                    None => break,
                }
            }
            Err(e) => {
                note(
                    &mut out,
                    e,
                    "No se pudieron leer los catálogos de datos (athena:ListDataCatalogs)",
                )?;
                break;
            }
        }
    }

    if let Some(db) = database.filter(|d| !d.is_empty()) {
        match s
            .client
            .get_database()
            .catalog_name(&s.catalog)
            .database_name(db)
            .send()
            .await
            .map_err(err)
        {
            Ok(resp) => {
                let mut params: Vec<(&String, &String)> = resp
                    .database()
                    .and_then(|d| d.parameters())
                    .map(|p| p.iter().collect())
                    .unwrap_or_default();
                params.sort();
                for (k, v) in params {
                    let mut x = Setting::database(k.clone(), Some(v.clone()));
                    x.category = Some("Database (DBPROPERTIES)".into());
                    x.kind = Some("string".into());
                    x.source = Some("database".into());
                    x.restart = Some(false);
                    x.host_specific = host_specific(k);
                    if secret(k) {
                        x.seal();
                    }
                    out.settings.push(x);
                }
            }
            Err(e) => note(
                &mut out,
                e,
                &format!("No se pudieron leer las propiedades de la base «{db}»"),
            )?,
        }
    }
    Ok(out)
}

/// `UpdateWorkGroup`'s `ConfigurationUpdates` member for one setting, or
/// `None` when the API has no such field.
fn update(updates: &mut Map<String, Json>, field: &str, value: Option<&str>) -> Option<()> {
    let flag = |v: &str| match v.trim().to_ascii_lowercase().as_str() {
        "true" => Some(json!(true)),
        "false" => Some(json!(false)),
        _ => None,
    };
    match (field, value) {
        ("enforce_work_group_configuration", Some(v)) => {
            updates.insert("EnforceWorkGroupConfiguration".into(), flag(v)?);
        }
        ("publish_cloud_watch_metrics_enabled", Some(v)) => {
            updates.insert("PublishCloudWatchMetricsEnabled".into(), flag(v)?);
        }
        ("requester_pays_enabled", Some(v)) => {
            updates.insert("RequesterPaysEnabled".into(), flag(v)?);
        }
        ("enable_minimum_encryption_configuration", Some(v)) => {
            updates.insert("EnableMinimumEncryptionConfiguration".into(), flag(v)?);
        }
        ("bytes_scanned_cutoff_per_query", Some(v)) => {
            updates.insert(
                "BytesScannedCutoffPerQuery".into(),
                json!(v.trim().parse::<i64>().ok()?),
            );
        }
        ("bytes_scanned_cutoff_per_query", None) => {
            updates.insert("RemoveBytesScannedCutoffPerQuery".into(), json!(true));
        }
        ("engine_version", Some(v)) => {
            updates.insert(
                "EngineVersion".into(),
                json!({ "SelectedEngineVersion": v }),
            );
        }
        ("additional_configuration", Some(v)) => {
            updates.insert("AdditionalConfiguration".into(), json!(v));
        }
        ("execution_role", Some(v)) => {
            updates.insert("ExecutionRole".into(), json!(v));
        }
        ("managed_query_results_enabled", Some(v)) => {
            updates.insert(
                "ManagedQueryResultsConfigurationUpdates".into(),
                json!({ "Enabled": flag(v)? }),
            );
        }
        (
            "output_location"
            | "encryption_option"
            | "kms_key"
            | "expected_bucket_owner"
            | "s3_acl_option",
            v,
        ) => {
            let r = updates
                .entry("ResultConfigurationUpdates")
                .or_insert_with(|| json!({}));
            let r = r.as_object_mut()?;
            match (field, v) {
                ("output_location", Some(v)) => {
                    r.insert("OutputLocation".into(), json!(v));
                }
                ("output_location", None) => {
                    r.insert("RemoveOutputLocation".into(), json!(true));
                }
                ("expected_bucket_owner", Some(v)) => {
                    r.insert("ExpectedBucketOwner".into(), json!(v));
                }
                ("expected_bucket_owner", None) => {
                    r.insert("RemoveExpectedBucketOwner".into(), json!(true));
                }
                ("s3_acl_option", Some(v)) => {
                    r.insert("AclConfiguration".into(), json!({ "S3AclOption": v }));
                }
                ("s3_acl_option", None) => {
                    r.insert("RemoveAclConfiguration".into(), json!(true));
                }
                ("encryption_option", None) => {
                    r.insert("RemoveEncryptionConfiguration".into(), json!(true));
                }
                ("encryption_option", Some(v)) => {
                    let e = r
                        .entry("EncryptionConfiguration")
                        .or_insert_with(|| json!({}));
                    e["EncryptionOption"] = json!(v);
                }
                ("kms_key", Some(v)) => {
                    let e = r
                        .entry("EncryptionConfiguration")
                        .or_insert_with(|| json!({}));
                    e["KmsKey"] = json!(v);
                }
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(())
}

/// `v` as one word of a POSIX shell: as it is when no shell reads any of
/// its characters specially, otherwise in single quotes (a `'` written as
/// `'\''`). The values come from another server or a snapshot, and the user
/// may paste the command into a terminal.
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

/// `v` as JSON text that no shell reads anything into: every character of a
/// string other than letters, digits, spaces and `@+:,./_-` goes as a
/// `\uXXXX` escape (a surrogate pair above the BMP), so the text holds no
/// quote, `;`, `&`, `|`, `$`, backtick, `%`, `^` or `\` of its own. The
/// command is pasted into whatever shell the user has (POSIX, PowerShell,
/// cmd.exe), and quoting is different in each; the AWS CLI reads the escapes
/// back to the same value.
fn shell_safe_json(v: &Json) -> String {
    fn string(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            if c.is_ascii_alphanumeric()
                || matches!(c, ' ' | '@' | '+' | ':' | ',' | '.' | '/' | '_' | '-')
            {
                out.push(c);
            } else {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
        out.push('"');
    }
    match v {
        Json::String(s) => {
            let mut out = String::new();
            string(s, &mut out);
            out
        }
        Json::Array(a) => format!(
            "[{}]",
            a.iter().map(shell_safe_json).collect::<Vec<_>>().join(",")
        ),
        Json::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| {
                    let mut key = String::new();
                    string(k, &mut key);
                    format!("{key}:{}", shell_safe_json(v))
                })
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// The statements that give the database `changes`; the workgroup's as a
/// warning with the `aws athena update-work-group` command.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut updates = Map::new();
    let mut state = None;
    let mut by_hand = Vec::new();
    let mut props = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        let value = c.value.as_deref();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                let Some(field) = name.strip_prefix("workgroup.") else {
                    out.warnings.push(format!(
                        "«{name}» no es una opción del workgroup: quedó afuera."
                    ));
                    continue;
                };
                match (field, value) {
                    ("name", _) => out.warnings.push(
                        "El nombre del workgroup es propio de cada uno: quedó afuera.".into(),
                    ),
                    // It reaches a shell command: only the API's two words.
                    ("state", Some(v @ ("ENABLED" | "DISABLED"))) => state = Some(v),
                    ("state", _) => out.warnings.push(
                        "El estado del workgroup tiene que ser ENABLED o DISABLED: quedó afuera."
                            .into(),
                    ),
                    _ => {
                        if update(&mut updates, field, value).is_none() {
                            by_hand.push(match value {
                                Some(v) => format!("{field} = {v}"),
                                None => format!("{field}: quitarlo"),
                            });
                        }
                    }
                }
            }
            SCOPE_DATABASE => {
                let valid = !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'));
                match value {
                    _ if !valid => out.warnings.push(format!(
                        "«{name}» no es un nombre de propiedad: quedó afuera."
                    )),
                    // Athena's DDL writes a quote as `\'`, which the editor's
                    // splitter (Trino's dialect) reads as the string's end:
                    // a value with either can't be written safely.
                    Some(v) if v.contains(['\'', '\\']) => out.warnings.push(format!(
                        "El valor de «{name}» tiene «'» o «\\», que el script no puede escribir sin riesgo: quedó afuera."
                    )),
                    Some(v) if !v.chars().any(char::is_control) => {
                        props.push(format!("{} = {}", lit(name), lit(v)))
                    }
                    Some(_) => out.warnings.push(format!(
                        "El valor de «{name}» tiene caracteres de control: quedó afuera."
                    )),
                    None => out.warnings.push(format!(
                        "Athena no borra propiedades de una base: «{name}» quedó afuera (se puede \
                         dejar vacía con SET DBPROPERTIES ('{name}' = ''))."
                    )),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if !props.is_empty() {
        match changes.database.as_deref().filter(|d| !d.is_empty()) {
            Some(db) => out.statements.push(format!(
                "ALTER DATABASE {} SET DBPROPERTIES ({})",
                q(db),
                props.join(", ")
            )),
            None => out.warnings.push(
                "Las propiedades son de la base y no se indicó cuál: quedaron afuera.".into(),
            ),
        }
    }
    if !updates.is_empty() || state.is_some() {
        let mut cmd = String::from("aws athena update-work-group --work-group <workgroup>");
        if let Some(st) = state {
            cmd.push_str(&format!(" --state {st}"));
        }
        if !updates.is_empty() {
            cmd.push_str(&format!(
                " --configuration-updates {}",
                sh_quote(&shell_safe_json(&Json::Object(updates)))
            ));
        }
        out.warnings.push(format!(
            "Un workgroup no cambia por SQL: cambialo en la consola de Athena (Workgroups → \
             Editar) o con la API (UpdateWorkGroup, permiso athena:UpdateWorkGroup): {cmd}"
        ));
    }
    if !by_hand.is_empty() {
        out.warnings.push(format!(
            "Cambialo a mano en la consola de Athena (Workgroups → Editar): {}.",
            by_hand.join("; ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Catálogo de datos «{}»: se crea o borra en la consola de Athena o con \
             CreateDataCatalog / DeleteDataCatalog (y su conector, si es Lambda): quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::tests::{fake_athena, fake_session};
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};
    use std::sync::Arc;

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
    fn database_statement_and_workgroup_command() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(SCOPE_DATABASE, "owner", Some("ana o'neil")),
                change(SCOPE_DATABASE, "tier", Some("gold")),
                change(SCOPE_DATABASE, "viejo", None),
                change(SCOPE_DATABASE, "x'); DROP", Some("1")),
                change(
                    SCOPE_SERVER,
                    "workgroup.enforce_work_group_configuration",
                    Some("true"),
                ),
                change(
                    SCOPE_SERVER,
                    "workgroup.bytes_scanned_cutoff_per_query",
                    None,
                ),
                change(
                    SCOPE_SERVER,
                    "workgroup.engine_version",
                    Some("Athena engine version 3"),
                ),
                change(SCOPE_SERVER, "workgroup.output_location", Some("s3://b/r/")),
                change(SCOPE_SERVER, "workgroup.encryption_option", Some("SSE_KMS")),
                change(SCOPE_SERVER, "workgroup.kms_key", Some("arn:aws:kms:k")),
                change(SCOPE_SERVER, "workgroup.state", Some("DISABLED")),
                change(
                    SCOPE_SERVER,
                    "workgroup.engine.max_concurrent_dpus",
                    Some("20"),
                ),
                change(SCOPE_SERVER, "workgroup.name", Some("prod")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "ddb".into(),
                kind: "data catalog".into(),
                version: None,
                action: EXTENSION_INSTALL.into(),
            }],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["ALTER DATABASE `ventas` SET DBPROPERTIES ('tier' = 'gold')"]
        );
        let has = |needle: &str| {
            assert!(
                s.warnings.iter().any(|w| w.contains(needle)),
                "{needle}: {:#?}",
                s.warnings
            )
        };
        has("«viejo» quedó afuera");
        // A quote or a backslash would end the string early in the editor.
        has("El valor de «owner» tiene «'» o «\\»");
        has("«x'); DROP» no es un nombre de propiedad");
        has("aws athena update-work-group --work-group <workgroup> --state DISABLED --configuration-updates '{");
        // The JSON's key order depends on serde_json's features.
        for field in [
            r#""EnforceWorkGroupConfiguration":true"#,
            r#""RemoveBytesScannedCutoffPerQuery":true"#,
            r#""EngineVersion":{"SelectedEngineVersion":"Athena engine version 3"}"#,
            r#""OutputLocation":"s3://b/r/""#,
            r#""EncryptionOption":"SSE_KMS""#,
            r#""KmsKey":"arn:aws:kms:k""#,
        ] {
            has(field);
        }
        has("engine.max_concurrent_dpus = 20");
        has("El nombre del workgroup");
        has("Catálogo de datos «ddb»");
    }

    #[test]
    fn workgroup_command_is_safe_to_paste() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change(
                    SCOPE_SERVER,
                    "workgroup.output_location",
                    Some("s3://b/x'; touch /tmp/p; echo '"),
                ),
                change(
                    SCOPE_SERVER,
                    "workgroup.state",
                    Some("DISABLED; touch /tmp/p"),
                ),
            ],
            extensions: vec![],
        })
        .unwrap();
        let cmd = s
            .warnings
            .iter()
            .find(|w| w.contains("aws athena"))
            .unwrap();
        assert!(
            cmd.ends_with(
                r#"--work-group <workgroup> --configuration-updates '{"ResultConfigurationUpdates":{"OutputLocation":"s3://b/x\u0027\u003b touch /tmp/p\u003b echo \u0027"}}'"#
            ),
            "{cmd}"
        );
        assert!(
            s.warnings
                .iter()
                .any(|w| w.contains("ENABLED o DISABLED") && !w.contains("touch")),
            "{:#?}",
            s.warnings
        );
    }

    /// The command is pasted into PowerShell or cmd.exe as often as into a
    /// POSIX shell: a hostile value has no character any of them reads.
    #[test]
    fn workgroup_command_has_no_shell_metacharacters_in_values() {
        let hostile = "x'; calc; ' \" & calc & \" $(id) `id` %PATH% ^ | > < \\ é 😀";
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![change(
                "server",
                "workgroup.additional_configuration",
                Some(hostile),
            )],
            extensions: vec![],
        })
        .unwrap();
        let cmd = s
            .warnings
            .iter()
            .find(|w| w.contains("aws athena"))
            .unwrap();
        let arg = cmd.split("--configuration-updates ").nth(1).unwrap();
        for c in ['`', '$', '&', ';', '|', '<', '>', '%', '^'] {
            assert!(!arg.contains(c), "{c:?} in {arg}");
        }
        // Only the two quotes that wrap the whole argument are single.
        assert_eq!(arg.matches('\'').count(), 2, "{arg}");
        // The JSON still reads back as the same value.
        let json: Json = serde_json::from_str(arg.trim_matches('\'')).unwrap();
        assert_eq!(json["AdditionalConfiguration"], hostile);
    }

    #[test]
    fn shell_words() {
        assert_eq!(sh_quote("DISABLED"), "DISABLED");
        assert_eq!(sh_quote("s3://b/r/"), "s3://b/r/");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("$(id)"), "'$(id)'");
        assert_eq!(sh_quote("~/x"), "'~/x'");
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
    }

    #[tokio::test]
    async fn reads_workgroup_catalogs_and_database() {
        let url = fake_athena(Arc::new(|op, body| match op {
            "getworkgroup" => {
                assert_eq!(body["WorkGroup"], "primary");
                (
                    200,
                    json!({ "WorkGroup": {
                        "Name": "primary", "State": "ENABLED",
                        "Configuration": {
                            "ResultConfiguration": {
                                "OutputLocation": "s3://b/results/",
                                "EncryptionConfiguration": { "EncryptionOption": "SSE_S3" },
                            },
                            "EnforceWorkGroupConfiguration": true,
                            "PublishCloudWatchMetricsEnabled": false,
                            "BytesScannedCutoffPerQuery": 10_000_000_000u64,
                            "RequesterPaysEnabled": false,
                            "EngineVersion": {
                                "SelectedEngineVersion": "AUTO",
                                "EffectiveEngineVersion": "Athena engine version 3",
                            },
                        },
                    }})
                    .to_string(),
                )
            }
            "listdatacatalogs" => match body.get("NextToken").and_then(Json::as_str) {
                None => (
                    200,
                    json!({ "DataCatalogsSummary": [
                        { "CatalogName": "AwsDataCatalog", "Type": "GLUE" },
                    ], "NextToken": "2" })
                    .to_string(),
                ),
                Some(_) => (
                    200,
                    json!({ "DataCatalogsSummary": [
                        { "CatalogName": "ddb", "Type": "LAMBDA", "Status": "CREATE_FAILED" },
                    ]})
                    .to_string(),
                ),
            },
            "getdatabase" => (
                200,
                json!({ "Database": { "Name": "db", "Parameters": {
                    "location": "s3://b/db/", "tier": "gold", "api_token": "s3cr3t",
                }}})
                .to_string(),
            ),
            other => panic!("unexpected {other}"),
        }))
        .await;
        let mut s = fake_session(&url);
        let got = read(&mut s, Some("db")).await.unwrap();
        assert_eq!(got.version, "Athena engine version 3");
        assert_eq!(got.edition.as_deref(), Some("Athena SQL"));
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let find = |scope: &str, name: &str| {
            got.settings
                .iter()
                .find(|x| x.scope == scope && x.name == name)
                .unwrap_or_else(|| panic!("{name}: {:#?}", got.settings))
        };
        let cutoff = find(SCOPE_SERVER, "workgroup.bytes_scanned_cutoff_per_query");
        assert_eq!(cutoff.value.as_deref(), Some("10000000000"));
        assert_eq!(cutoff.unit.as_deref(), Some("B"));
        assert_eq!(
            find(SCOPE_SERVER, "workgroup.engine_version")
                .value
                .as_deref(),
            Some("AUTO")
        );
        assert!(find(SCOPE_SERVER, "workgroup.output_location").host_specific);
        assert!(find(SCOPE_SERVER, "workgroup.name").host_specific);
        assert!(!find(SCOPE_SERVER, "workgroup.enforce_work_group_configuration").host_specific);
        assert_eq!(
            find(SCOPE_SERVER, "workgroup.encryption_option")
                .value
                .as_deref(),
            Some("SSE_S3")
        );
        assert_eq!(find(SCOPE_DATABASE, "tier").value.as_deref(), Some("gold"));
        assert!(find(SCOPE_DATABASE, "location").host_specific);
        let token = find(SCOPE_DATABASE, "api_token");
        assert_eq!(token.value, None);
        assert!(token.hash.is_some());
        let catalogs: Vec<(&str, Option<&str>)> = got
            .extensions
            .iter()
            .map(|e| (e.name.as_str(), e.status.as_deref()))
            .collect();
        assert_eq!(
            catalogs,
            [
                ("AwsDataCatalog", Some("GLUE")),
                ("ddb", Some("LAMBDA (CREATE_FAILED)"))
            ]
        );
    }

    #[tokio::test]
    async fn denied_calls_are_notes() {
        let url = fake_athena(Arc::new(|_, _| {
            (
                400,
                json!({ "__type": "AccessDeniedException", "message": "not allowed" }).to_string(),
            )
        }))
        .await;
        let mut s = fake_session(&url);
        let got = read(&mut s, Some("db")).await.unwrap();
        assert_eq!(got.version, "Amazon Athena");
        assert!(got.settings.is_empty());
        assert_eq!(got.notes.len(), 4, "{:?}", got.notes);
    }
}
