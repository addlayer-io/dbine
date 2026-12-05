//! "Comparar configuración" (docs/config-compare.md) on Snowflake.
//!
//! - **Account:** every row of `SHOW PARAMETERS IN ACCOUNT` (session,
//!   object and account parameters at the account's level) with its value,
//!   default, the level it was set at, type and description.
//! - **Database:** `SHOW PARAMETERS IN DATABASE` of the database asked (its
//!   own values and the ones it inherits, the level says which).
//! - **Applications** (`SHOW APPLICATIONS`, Snowflake Native Apps) as
//!   extensions, with their version and patch.
//! - **Edition:** `SHOW ORGANIZATION ACCOUNTS` (ORGADMIN only; else a note).
//! - **Script:** `ALTER ACCOUNT SET` / `UNSET`, `ALTER DATABASE … SET` /
//!   `UNSET`; `ALTER APPLICATION … UPGRADE` and `DROP APPLICATION`. A
//!   Native App to install comes from its listing: a warning.

use crate::ddl::{lit, Row};
use crate::SnowflakeSession;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{qualified_name, Quote};
use dbine_driver::{Error, Result, SyncScript};

/// `SHOW PARAMETERS`' type as the contract's kind.
fn kind(ty: &str) -> Option<&'static str> {
    Some(match ty.to_ascii_uppercase().as_str() {
        "BOOLEAN" => "bool",
        "NUMBER" | "INTEGER" => "integer",
        "FLOAT" | "DOUBLE" => "real",
        "STRING" => "string",
        _ => return None,
    })
}

/// The unit Snowflake writes in a parameter's name
/// (`STATEMENT_TIMEOUT_IN_SECONDS`, `DATA_RETENTION_TIME_IN_DAYS`).
fn unit(name: &str) -> Option<&'static str> {
    let n = name.to_ascii_uppercase();
    [
        ("_IN_SECONDS", "s"),
        ("_IN_MINUTES", "min"),
        ("_IN_HOURS", "h"),
        ("_IN_DAYS", "d"),
    ]
    .iter()
    .find(|(suffix, _)| n.ends_with(suffix))
    .map(|(_, u)| *u)
}

/// A parameter whose value may hold a credential.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    ["PASSWORD", "SECRET", "TOKEN", "CREDENTIAL", "PRIVATE_KEY"]
        .iter()
        .any(|w| n.contains(w))
        && !n.contains("POLICY")
}

/// A parameter name as `ALTER … SET` takes it (letters, digits, `_`).
fn param_name(name: &str) -> bool {
    !name.is_empty()
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A value for `ALTER … SET`: booleans and numbers bare, the rest quoted.
fn value_sql(v: &str) -> String {
    let number = !v.is_empty()
        && v.parse::<f64>().is_ok()
        && v.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'));
    if number {
        v.to_string()
    } else if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        v.to_ascii_uppercase()
    } else {
        lit(v)
    }
}

/// What can't be read becomes a note; a lost connection is an error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if !e.is_query() && !matches!(e, Error::AuthFailed(_)) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {e}"));
    Ok(())
}

/// One `SHOW PARAMETERS` row.
fn parameter(r: &Row, scope: &str) -> Option<Setting> {
    let name = r.get("key")?.clone();
    let get = |k: &str| r.get(k).cloned();
    let ty = get("type").unwrap_or_default();
    let level = get("level").unwrap_or_default();
    let mut s = Setting {
        scope: scope.into(),
        category: Some(if scope == SCOPE_DATABASE {
            "Database".into()
        } else {
            "Account".into()
        }),
        kind: kind(&ty).map(str::to_string),
        unit: unit(&name).map(str::to_string),
        value: get("value"),
        default: get("default"),
        source: Some(if level.is_empty() {
            "default".into()
        } else {
            level
        }),
        description: get("description").filter(|d| !d.is_empty()),
        restart: Some(false),
        name,
        ..Default::default()
    };
    if secret(&s.name) {
        s.seal();
    }
    Some(s)
}

pub(crate) async fn read(
    s: &mut SnowflakeSession,
    database: Option<&str>,
) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let row = s
        .text_rows("SELECT CURRENT_VERSION(), CURRENT_ACCOUNT_NAME()", &[])
        .await?
        .into_iter()
        .next()
        .unwrap_or_default();
    let cell = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    out.version = cell(0);
    let account = cell(1);
    match s
        .named_rows(&format!(
            "SHOW ORGANIZATION ACCOUNTS LIKE {}",
            lit(&account)
        ))
        .await
    {
        Ok(rows) => out.edition = rows.first().and_then(|r| r.get("edition").cloned()),
        Err(e) if e.is_query() => out.notes.push(
            "La edición de la cuenta (Standard, Enterprise, Business Critical…) solo la muestra \
             SHOW ORGANIZATION ACCOUNTS, con el rol ORGADMIN."
                .into(),
        ),
        Err(e) => return Err(e),
    }

    match s.named_rows("SHOW PARAMETERS IN ACCOUNT").await {
        Ok(rows) => out
            .settings
            .extend(rows.iter().filter_map(|r| parameter(r, SCOPE_SERVER))),
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los parámetros de la cuenta (SHOW PARAMETERS IN ACCOUNT)",
        )?,
    }

    if let Some(db) = database.filter(|d| !d.is_empty()) {
        let sql = format!(
            "SHOW PARAMETERS IN DATABASE {}",
            qualified_name(Quote::Double, None, db)
        );
        match s.named_rows(&sql).await {
            Ok(rows) => out
                .settings
                .extend(rows.iter().filter_map(|r| parameter(r, SCOPE_DATABASE))),
            Err(e) => note(
                &mut out,
                e,
                &format!("No se pudieron leer los parámetros de la base «{db}»"),
            )?,
        }
    }

    match s.named_rows("SHOW APPLICATIONS").await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = r.get("name").cloned() else {
                    continue;
                };
                let version = r.get("version").filter(|v| !v.is_empty()).map(|v| {
                    match r.get("patch").filter(|p| !p.is_empty()) {
                        Some(p) => format!("{v}.{p}"),
                        None => v.clone(),
                    }
                });
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version,
                    kind: "application".into(),
                    status: r.get("upgrade_state").filter(|v| !v.is_empty()).cloned(),
                });
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer las aplicaciones (SHOW APPLICATIONS)",
        )?,
    }
    Ok(out)
}

/// The statements that give the account and the database `changes`.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut account = false;
    for c in &changes.settings {
        let name = c.name.as_str();
        if !param_name(name) {
            out.warnings.push(format!(
                "«{name}» no es un nombre de parámetro: quedó afuera."
            ));
            continue;
        }
        let target = match c.scope.as_str() {
            SCOPE_SERVER => {
                account = true;
                "ACCOUNT".to_string()
            }
            SCOPE_DATABASE => match changes.database.as_deref().filter(|d| !d.is_empty()) {
                Some(db) => format!("DATABASE {}", qualified_name(Quote::Double, None, db)),
                None => {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                }
            },
            other => {
                out.warnings.push(format!(
                    "«{name}»: alcance «{other}» desconocido: quedó afuera."
                ));
                continue;
            }
        };
        out.statements.push(match &c.value {
            Some(v) => format!("ALTER {target} SET {name} = {}", value_sql(v)),
            None => format!("ALTER {target} UNSET {name}"),
        });
    }
    if account {
        out.warnings.push(
            "ALTER ACCOUNT necesita el rol ACCOUNTADMIN. Un valor puesto a un usuario, una \
             sesión o un objeto gana sobre el de la cuenta."
                .into(),
        );
    }
    for e in &changes.extensions {
        let name = qualified_name(Quote::Double, None, &e.name);
        match e.action.as_str() {
            EXTENSION_INSTALL => out.warnings.push(format!(
                "Aplicación «{}»: se instala desde su listing (Marketplace o compartido): \
                 quedó afuera.",
                e.name
            )),
            EXTENSION_UPDATE => {
                out.statements
                    .push(format!("ALTER APPLICATION {name} UPGRADE"));
                out.warnings.push(format!(
                    "ALTER APPLICATION {} UPGRADE la lleva a la versión que publica su \
                     proveedor, que puede no ser la de la otra cuenta.",
                    e.name
                ));
            }
            EXTENSION_REMOVE => {
                out.statements.push(format!("DROP APPLICATION {name}"));
                out.warnings.push(format!(
                    "DROP APPLICATION {} borra la aplicación y lo que creó en la cuenta.",
                    e.name
                ));
            }
            other => out.warnings.push(format!(
                "Aplicación «{}»: acción «{other}» desconocida: quedó afuera.",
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
    fn account_and_database_script() {
        let s = script(&SettingsChanges {
            database: Some("Ventas".into()),
            settings: vec![
                change(SCOPE_SERVER, "STATEMENT_TIMEOUT_IN_SECONDS", Some("3600")),
                change(
                    SCOPE_SERVER,
                    "TIMEZONE",
                    Some("America/Argentina/Buenos_Aires"),
                ),
                change(SCOPE_SERVER, "QUOTED_IDENTIFIERS_IGNORE_CASE", Some("true")),
                change(SCOPE_SERVER, "LOG_LEVEL", None),
                change(SCOPE_DATABASE, "DATA_RETENTION_TIME_IN_DAYS", Some("7")),
                change(SCOPE_DATABASE, "DEFAULT_DDL_COLLATION", Some("es-ci")),
                change(SCOPE_DATABASE, "MAX_DATA_EXTENSION_TIME_IN_DAYS", None),
                change(SCOPE_SERVER, "X; DROP", Some("1")),
            ],
            extensions: vec![
                ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "app_a".into(),
                    kind: "application".into(),
                    version: Some("V1_0.2".into()),
                    action: EXTENSION_UPDATE.into(),
                },
                ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "app_b".into(),
                    kind: "application".into(),
                    version: None,
                    action: EXTENSION_REMOVE.into(),
                },
                ExtensionChange {
                    scope: SCOPE_SERVER.into(),
                    name: "app_c".into(),
                    kind: "application".into(),
                    version: None,
                    action: EXTENSION_INSTALL.into(),
                },
            ],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER ACCOUNT SET STATEMENT_TIMEOUT_IN_SECONDS = 3600",
                "ALTER ACCOUNT SET TIMEZONE = 'America/Argentina/Buenos_Aires'",
                "ALTER ACCOUNT SET QUOTED_IDENTIFIERS_IGNORE_CASE = TRUE",
                "ALTER ACCOUNT UNSET LOG_LEVEL",
                "ALTER DATABASE \"Ventas\" SET DATA_RETENTION_TIME_IN_DAYS = 7",
                "ALTER DATABASE \"Ventas\" SET DEFAULT_DDL_COLLATION = 'es-ci'",
                "ALTER DATABASE \"Ventas\" UNSET MAX_DATA_EXTENSION_TIME_IN_DAYS",
                "ALTER APPLICATION \"app_a\" UPGRADE",
                "DROP APPLICATION \"app_b\"",
            ]
        );
        assert!(s.warnings.iter().any(|w| w.contains("«X; DROP»")));
        assert!(s.warnings.iter().any(|w| w.contains("ACCOUNTADMIN")));
        assert!(s.warnings.iter().any(|w| w.contains("«app_c»")));
    }

    #[test]
    fn parameter_rows() {
        let row: Row = [
            ("key", "STATEMENT_TIMEOUT_IN_SECONDS"),
            ("value", "3600"),
            ("default", "172800"),
            ("level", "ACCOUNT"),
            ("description", "Timeout in seconds for statements."),
            ("type", "NUMBER"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let p = parameter(&row, SCOPE_SERVER).unwrap();
        assert_eq!(p.unit.as_deref(), Some("s"));
        assert_eq!(p.kind.as_deref(), Some("integer"));
        assert_eq!(p.source.as_deref(), Some("ACCOUNT"));
        assert_eq!(p.default.as_deref(), Some("172800"));
        assert_eq!(unit("DATA_RETENTION_TIME_IN_DAYS"), Some("d"));
        assert_eq!(kind("BOOLEAN"), Some("bool"));
        assert!(!secret("PASSWORD_POLICY"));
        assert!(secret("SOME_SECRET"));
    }
}
