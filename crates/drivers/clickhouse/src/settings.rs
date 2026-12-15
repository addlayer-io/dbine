//! "Comparar configuración" (docs/config-compare.md) on ClickHouse and
//! Timeplus Proton.
//!
//! - **Settings profile:** every row of `system.settings` (the settings a
//!   query gets: the server's defaults with the user's profile on top), with
//!   its type, default and whether the profile changed it. Aliases and
//!   obsolete settings are left out. The ones DBine itself sends on every
//!   request (`readonly`, `default_format`, the output settings) are marked
//!   host-specific, as set by the client. `auto(N)` (`max_threads`…) is
//!   reported as `auto`: `N` is the host's cores.
//! - **Server configuration** (`config.xml`): every row of
//!   `system.server_settings` (23.x+) as `config.<name>`, and of
//!   `system.merge_tree_settings` as `config.merge_tree.<name>`: the path
//!   of the element in the configuration file. The prefix keeps them apart
//!   from the profile's settings, which share some names and are changed
//!   with SQL. `changeable_without_restart` says which need a restart.
//! - **Database:** the session's database engine and the settings of its
//!   `SETTINGS` clause.
//! - **Script:** profile settings with `ALTER SETTINGS PROFILE default
//!   MODIFY SETTINGS` / `DROP SETTINGS` (24.12+; Proton and older servers
//!   get the `users.xml` snippet instead), database settings with `ALTER
//!   DATABASE … MODIFY SETTING`; the configuration file's settings can't be
//!   set by SQL: the warning carries the `config.d/` snippet.
//!
//! ClickHouse has no extensions. Values that can hold a credential are
//! sealed; paths, ports and hosts are host-specific.

use crate::properties::{engine_settings, setting_name, setting_value};
use crate::schema::q;
use crate::{exception_code, read_rows, text, Body, ClickHouseSession, Flavor, OUTPUT_SETTINGS};
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, QueryOutcome, Result, SyncScript};
use std::collections::{BTreeMap, HashMap};

/// The name prefix of the configuration file's settings.
const CONFIG: &str = "config.";
/// … and of its `<merge_tree>` section.
const MERGE_TREE: &str = "merge_tree.";
/// `UNKNOWN_TABLE` (a system table this version or flavor lacks).
const UNKNOWN_TABLE: u32 = 60;
/// `ACCESS_DENIED`: no grant to read a system table.
const ACCESS_DENIED: u32 = 497;
/// The profile [`script`] changes: the server's `default_profile`.
const PROFILE: &str = "default";

type Row = HashMap<String, String>;

/// A ClickHouse type (`system.settings.type`) as the contract's kind.
fn kind(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "Bool" => "bool",
        "UInt64" | "Int64" | "UInt32" | "Int32" | "UInt8" | "NonZeroUInt64" | "Milliseconds" => {
            "integer"
        }
        // `Seconds` takes fractions (`0.5`).
        "Float" | "Double" | "Seconds" => "real",
        // `auto`, `auto(N)` or a number.
        "MaxThreads" | "UInt64Auto" | "FloatAuto" => "string",
        "String" | "Char" | "URI" | "Timezone" | "Map" => "string",
        "" => return None,
        // The rest are enums (`LoadBalancing`, `JoinAlgorithm`, `BoolAuto`…).
        t if t.starts_with(|c: char| c.is_ascii_uppercase()) => "enum",
        _ => return None,
    })
}

/// The unit of a number: the type's (`Seconds`, `Milliseconds`) or the
/// name's suffix (`…_bytes`, `…_ms`), as ClickHouse documents them.
fn unit(name: &str, ty: &str) -> Option<&'static str> {
    match ty {
        "Seconds" => return Some("s"),
        "Milliseconds" => return Some("ms"),
        _ => {}
    }
    if !matches!(kind(ty), Some("integer" | "real")) {
        return None;
    }
    let n = name.rsplit('.').next().unwrap_or(name);
    [
        ("_bytes", "B"),
        ("_ms", "ms"),
        ("_milliseconds", "ms"),
        ("_sec", "s"),
        ("_seconds", "s"),
        ("_us", "us"),
        ("_microseconds", "us"),
        ("_ns", "ns"),
    ]
    .iter()
    .find(|(suffix, _)| n.ends_with(suffix))
    .map(|(_, u)| *u)
}

/// A setting that may hold a credential (`ai_function_*_credentials`,
/// `kafka_schema_registry_credentials`…): strings only, so switches like
/// `display_secrets_in_show_and_select` stay readable.
fn secret(name: &str, ty: &str) -> bool {
    if !matches!(ty, "String" | "Map" | "URI" | "") {
        return false;
    }
    let n = name.to_ascii_lowercase();
    if n.ends_with("handler.name") {
        return false;
    }
    [
        "password",
        "secret",
        "credential",
        "passphrase",
        "token",
        "access_key",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// Paths, ports and hosts of this server (`path`, `tmp_path`,
/// `logger.log`, `openSSL.server.certificateFile`, `interserver_http_port`,
/// `keeper_hosts`…).
fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let last = n.rsplit('.').next().unwrap_or(&n);
    n == "config-file"
        || n.starts_with("logger.") && matches!(last, "log" | "errorlog")
        || last == "path"
        || last.ends_with("_path")
        || last.ends_with("file")
        || last.ends_with("_dir")
        || last == "port"
        || last.ends_with("_port")
        || last.ends_with("_host")
        || last.ends_with("_hosts")
        || last == "macros"
}

/// `auto(18)` is `auto` on any host.
fn auto_value(v: String) -> String {
    if v.starts_with("auto(") || v.starts_with("'auto(") {
        "auto".into()
    } else {
        v
    }
}

/// A system table's rows by column name (`SELECT *`: their columns vary by
/// version and flavor).
async fn named_rows(s: &ClickHouseSession, sql: &str, params: &[(&str, &str)]) -> Result<Vec<Row>> {
    let mut out = QueryOutcome::default();
    let body = s.send_with(sql, params, false, &[], None).await;
    if let Ok(Body::Rows(resp)) = body {
        let read = read_rows(resp, &mut out, 100_000, crate::Past::Count).await;
        s.done();
        read?;
    } else {
        s.done();
        body?;
    }
    let Some(r) = out.results.pop() else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .iter()
        .map(|row| names.iter().cloned().zip(row.iter().map(text)).collect())
        .collect())
}

fn get(r: &Row, col: &str) -> Option<String> {
    r.get(col).cloned()
}

fn flag(r: &Row, col: &str) -> bool {
    matches!(r.get(col).map(String::as_str), Some("1" | "true"))
}

/// A table this server doesn't have (`system.server_settings` before 23.x,
/// `system.merge_tree_settings` on Proton).
fn missing(e: &Error) -> bool {
    matches!(e, Error::Query(m) if exception_code(m) == Some(UNKNOWN_TABLE))
}

/// A failed read as a note: a query error, or a table the user has no
/// grant for (`ACCESS_DENIED`, which comes as HTTP 403). Any other error
/// (the connection, the password) is returned.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    match e {
        Error::Query(m) => out.notes.push(format!("{what}: {m}")),
        Error::AuthFailed(m) if exception_code(&m) == Some(ACCESS_DENIED) => {
            out.notes.push(format!("{what}: {m}"))
        }
        e => return Err(e),
    }
    Ok(())
}

impl ClickHouseSession {
    /// The settings DBine puts on its own requests: set by the client, not
    /// by the server's profile.
    fn client_settings(&self) -> Vec<&'static str> {
        let mut out = vec!["default_format"];
        if !self
            .conn
            .locked_settings
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            out.extend(OUTPUT_SETTINGS.iter().map(|(k, _)| *k));
        }
        if self.sends_readonly() {
            out.push("readonly");
        }
        out
    }
}

pub(crate) async fn read(s: &ClickHouseSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        edition: (s.flavor == Flavor::Timeplus).then(|| "Timeplus Proton".to_string()),
        ..Default::default()
    };
    out.version = s
        .rows("SELECT version()", &[])
        .await?
        .first()
        .and_then(|r| r.first())
        .map(text)
        .unwrap_or_default();

    // The configuration file first: its names win over the profile's
    // obsolete copies of them.
    let mut server_names = Vec::new();
    match named_rows(s, "SELECT * FROM system.server_settings ORDER BY name", &[]).await {
        Ok(rows) => {
            for r in rows {
                if flag(&r, "is_obsolete") {
                    continue;
                }
                let Some(name) = get(&r, "name") else {
                    continue;
                };
                server_names.push(name.clone());
                let ty = get(&r, "type").unwrap_or_default();
                out.settings.push(config_setting(
                    &format!("{CONFIG}{name}"),
                    &name,
                    &ty,
                    &r,
                    "Server (config.xml)",
                    match get(&r, "changeable_without_restart").as_deref() {
                        Some("No") => Some(true),
                        Some(_) => Some(false),
                        None => None,
                    },
                ));
            }
        }
        Err(e) if missing(&e) => out.notes.push(
            "Este servidor no tiene system.server_settings (llegó en ClickHouse 23.x): \
             la configuración de config.xml no se puede leer por SQL."
                .into(),
        ),
        Err(e) => note(
            &mut out,
            e,
            "No se pudo leer la configuración del servidor (system.server_settings)",
        )?,
    }

    let client = s.client_settings();
    match named_rows(s, "SELECT * FROM system.settings ORDER BY name", &[]).await {
        Ok(rows) => {
            for r in rows {
                let Some(name) = get(&r, "name") else {
                    continue;
                };
                if flag(&r, "is_obsolete")
                    || get(&r, "alias_for").is_some_and(|a| !a.is_empty())
                    || server_names.contains(&name)
                {
                    continue;
                }
                let ty = get(&r, "type").unwrap_or_default();
                let by_client = client.contains(&name.as_str());
                let tier = get(&r, "tier").filter(|t| !t.is_empty() && t != "Production");
                let mut setting = Setting {
                    category: Some(match tier {
                        Some(t) => format!("Settings profile / {t}"),
                        None => "Settings profile".into(),
                    }),
                    unit: unit(&name, &ty).map(str::to_string),
                    kind: kind(&ty).map(str::to_string),
                    default: get(&r, "default").map(auto_value),
                    source: Some(
                        if by_client {
                            "client"
                        } else if flag(&r, "changed") {
                            "settings profile"
                        } else {
                            "default"
                        }
                        .into(),
                    ),
                    description: get(&r, "description").filter(|d| !d.is_empty()),
                    restart: Some(false),
                    host_specific: by_client,
                    ..Setting::server(name.clone(), get(&r, "value").map(auto_value))
                };
                if secret(&name, &ty) {
                    setting.seal();
                }
                out.settings.push(setting);
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los settings del perfil (system.settings)",
        )?,
    }

    match named_rows(
        s,
        "SELECT * FROM system.merge_tree_settings ORDER BY name",
        &[],
    )
    .await
    {
        Ok(rows) => {
            for r in rows {
                if flag(&r, "is_obsolete") {
                    continue;
                }
                let Some(name) = get(&r, "name") else {
                    continue;
                };
                let ty = get(&r, "type").unwrap_or_default();
                out.settings.push(config_setting(
                    &format!("{CONFIG}{MERGE_TREE}{name}"),
                    &name,
                    &ty,
                    &r,
                    "MergeTree (config.xml)",
                    None,
                ));
            }
        }
        // Proton has no MergeTree settings table.
        Err(e) if missing(&e) => {}
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los settings de MergeTree (system.merge_tree_settings)",
        )?,
    }

    if let Some(db) = database.filter(|d| !d.is_empty()) {
        read_database(s, db, &mut out).await?;
    }
    Ok(out)
}

/// A setting of the configuration file, named by its path in it.
fn config_setting(
    full: &str,
    name: &str,
    ty: &str,
    r: &Row,
    category: &str,
    restart: Option<bool>,
) -> Setting {
    let mut setting = Setting {
        category: Some(category.into()),
        unit: unit(name, ty).map(str::to_string),
        kind: kind(ty).map(str::to_string),
        default: get(r, "default"),
        source: Some(
            if flag(r, "changed") {
                "configuration file"
            } else {
                "default"
            }
            .into(),
        ),
        description: get(r, "description").filter(|d| !d.is_empty()),
        restart,
        host_specific: host_specific(name),
        ..Setting::server(full, get(r, "value"))
    };
    if secret(name, ty) {
        setting.seal();
    }
    setting
}

/// The database's engine and the settings of its `SETTINGS` clause. Values
/// the server hides (`[HIDDEN]`, credentials) are left out.
async fn read_database(s: &ClickHouseSession, db: &str, out: &mut ServerSettings) -> Result<()> {
    // `SELECT *`: 22.x has no `engine_full`.
    let rows = match named_rows(
        s,
        "SELECT * FROM system.databases WHERE name = {db:String}",
        &[("db", db)],
    )
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            return note(
                out,
                e,
                &format!("No se pudo leer la base «{db}» (system.databases)"),
            )
        }
    };
    let Some(r) = rows.first() else {
        return Ok(());
    };
    out.settings.push(Setting {
        category: Some("Database".into()),
        kind: Some("string".into()),
        source: Some("CREATE DATABASE".into()),
        read_only: true,
        ..Setting::database("engine", get(r, "engine"))
    });
    let mut hidden = 0;
    for (name, value) in engine_settings(&get(r, "engine_full").unwrap_or_default()) {
        if value == "[HIDDEN]" {
            hidden += 1;
            continue;
        }
        let mut setting = Setting {
            category: Some("Database engine (SETTINGS)".into()),
            source: Some("CREATE DATABASE".into()),
            restart: Some(false),
            ..Setting::database(name.clone(), Some(value))
        };
        if secret(&name, "") {
            setting.seal();
        }
        out.settings.push(setting);
    }
    if hidden > 0 {
        out.notes.push(format!(
            "El servidor oculta {hidden} setting(s) de la base «{db}» ([HIDDEN]): no se comparan."
        ));
    }
    Ok(())
}

/// An XML element tree for the configuration file's snippet.
#[derive(Default)]
struct Xml {
    value: Option<String>,
    children: BTreeMap<String, Xml>,
}

impl Xml {
    fn insert(&mut self, path: &[&str], value: &str) {
        match path.split_first() {
            None => self.value = Some(value.to_string()),
            Some((head, rest)) => self
                .children
                .entry(head.to_string())
                .or_default()
                .insert(rest, value),
        }
    }

    fn render(&self, out: &mut String, depth: usize) {
        for (name, node) in &self.children {
            let pad = "  ".repeat(depth);
            match &node.value {
                Some(v) if node.children.is_empty() => {
                    out.push_str(&format!("{pad}<{name}>{}</{name}>\n", xml_text(v)));
                }
                _ => {
                    out.push_str(&format!("{pad}<{name}>\n"));
                    node.render(out, depth + 1);
                    out.push_str(&format!("{pad}</{name}>\n"));
                }
            }
        }
    }

    fn snippet(&self) -> String {
        let mut out = String::from("<clickhouse>\n");
        self.render(&mut out, 1);
        out.push_str("</clickhouse>");
        out
    }
}

fn xml_text(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// An element name of the configuration file (`max_concurrent_queries`,
/// `openSSL`, `config-file`).
fn xml_name(v: &str) -> bool {
    !v.is_empty()
        && v.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// The statements that give the server and the database `changes`.
pub(crate) fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut config = Xml::default();
    let mut config_reset = Vec::new();
    let mut restart = Vec::new();
    let mut reload = false;
    let mut profile = Xml::default();
    let (mut modify, mut drop) = (Vec::new(), Vec::new());
    let mut db_settings = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => {
                if let Some(path) = name.strip_prefix(CONFIG) {
                    let parts: Vec<&str> = path.split('.').collect();
                    if !parts.iter().all(|p| xml_name(p)) {
                        out.warnings
                            .push(format!("«{name}» no es un nombre válido: quedó afuera."));
                        continue;
                    }
                    match &c.value {
                        Some(v) => config.insert(&parts, v),
                        None => config_reset.push(path.to_string()),
                    }
                    if c.restart == Some(true) {
                        restart.push(path.to_string());
                    } else {
                        reload = true;
                    }
                    continue;
                }
                if !setting_name(name) {
                    out.warnings.push(format!(
                        "«{name}» no es un nombre de setting: quedó afuera."
                    ));
                    continue;
                }
                match &c.value {
                    Some(v) => {
                        modify.push(format!("{name} = {}", setting_value(v)));
                        profile.insert(&["profiles", PROFILE, name], v);
                    }
                    None => drop.push(name.to_string()),
                }
            }
            SCOPE_DATABASE => {
                if changes.database.as_deref().is_none_or(str::is_empty) {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                }
                if flavor == Flavor::Timeplus {
                    out.warnings.push(format!(
                        "«{name}»: Timeplus Proton no tiene ALTER DATABASE: quedó afuera."
                    ));
                    continue;
                }
                if name == "engine" {
                    out.warnings.push(
                        "El motor de la base no se cambia: se fija al crearla (CREATE DATABASE … ENGINE)."
                            .into(),
                    );
                    continue;
                }
                if !setting_name(name) {
                    out.warnings.push(format!(
                        "«{name}» no es un nombre de setting: quedó afuera."
                    ));
                    continue;
                }
                match &c.value {
                    Some(v) => db_settings.push(format!("{name} = {}", setting_value(v))),
                    None => out.warnings.push(format!(
                        "«{name}» de la base no vuelve a su valor por defecto con ALTER DATABASE \
                         (no hay RESET SETTING): hay que recrear la base sin él."
                    )),
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }

    // The settings profile.
    if !modify.is_empty() || !drop.is_empty() {
        match flavor {
            Flavor::ClickHouse => {
                let p = q(PROFILE);
                if !modify.is_empty() {
                    out.statements.push(format!(
                        "ALTER SETTINGS PROFILE {p} MODIFY SETTINGS {}",
                        modify.join(", ")
                    ));
                }
                if !drop.is_empty() {
                    out.statements.push(format!(
                        "ALTER SETTINGS PROFILE {p} DROP SETTINGS {}",
                        drop.join(", ")
                    ));
                }
                out.warnings.push(format!(
                    "Los settings de consulta se cambian en el perfil «{PROFILE}» (el default_profile \
                     del servidor); si los usuarios usan otro perfil, cambiá el nombre. MODIFY/DROP \
                     SETTINGS necesitan ClickHouse 24.12 o posterior. Un perfil definido en users.xml \
                     no se cambia por SQL: editá un archivo en users.d/ con\n{}",
                    profile.snippet()
                ));
            }
            Flavor::Timeplus => {
                out.warnings.push(format!(
                    "Timeplus Proton no cambia un setting suelto de un perfil por SQL (ALTER SETTINGS \
                     PROFILE … SETTINGS reemplaza todos): se configuran en users.xml (o un archivo en \
                     users.d/), perfil «{PROFILE}»:\n{}",
                    profile.snippet()
                ));
            }
        }
        if flavor == Flavor::Timeplus && !drop.is_empty() {
            out.warnings.push(format!(
                "Para volver a su valor por defecto, quitalos del perfil en users.xml: {}.",
                drop.join(", ")
            ));
        }
    }

    // The configuration file.
    if !config.children.is_empty() {
        out.warnings.push(format!(
            "La configuración del servidor no se cambia por SQL: va en config.xml, o mejor en un \
             archivo nuevo en config.d/:\n{}",
            config.snippet()
        ));
    }
    if !config_reset.is_empty() {
        out.warnings.push(format!(
            "Para volver a su valor por defecto, quitalos de config.xml y de config.d/: {}.",
            config_reset.join(", ")
        ));
    }
    if !restart.is_empty() {
        out.warnings.push(format!(
            "Necesitan reiniciar el servidor para tomar efecto: {}.",
            restart.join(", ")
        ));
    }
    if reload {
        out.warnings.push(
            "Los demás toman efecto al recargar la configuración (SYSTEM RELOAD CONFIG, o solos al \
             cambiar el archivo). En ClickHouse Cloud la configuración del servidor la administra \
             el servicio."
                .into(),
        );
    }

    if let (Some(db), false) = (changes.database.as_deref(), db_settings.is_empty()) {
        out.statements.push(format!(
            "ALTER DATABASE {} MODIFY SETTING {}",
            q(db),
            db_settings.join(", ")
        ));
        out.warnings.push(
            "ALTER DATABASE … MODIFY SETTING solo lo aceptan las bases MaterializedPostgreSQL y \
             DataLakeCatalog."
                .into(),
        );
    }

    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: ClickHouse no tiene extensiones: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

    fn change(
        scope: &str,
        name: &str,
        value: Option<&str>,
        restart: Option<bool>,
    ) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    #[test]
    fn profile_config_and_database_script() {
        let s = script(
            Flavor::ClickHouse,
            &SettingsChanges {
                database: Some("ventas".into()),
                settings: vec![
                    change(SCOPE_SERVER, "max_threads", Some("8"), Some(false)),
                    change(SCOPE_SERVER, "log_comment", Some("it's"), Some(false)),
                    change(SCOPE_SERVER, "max_block_size", None, Some(false)),
                    change(
                        SCOPE_SERVER,
                        "config.max_concurrent_queries",
                        Some("200"),
                        Some(false),
                    ),
                    change(
                        SCOPE_SERVER,
                        "config.logger.level",
                        Some("information"),
                        Some(true),
                    ),
                    change(
                        SCOPE_SERVER,
                        "config.logger.size",
                        Some("1000M"),
                        Some(true),
                    ),
                    change(
                        SCOPE_SERVER,
                        "config.merge_tree.parts_to_throw_insert",
                        Some("600"),
                        None,
                    ),
                    change(SCOPE_SERVER, "config.keep_alive_timeout", None, Some(true)),
                    change(
                        SCOPE_DATABASE,
                        "materialized_postgresql_tables_list",
                        Some("a,b"),
                        None,
                    ),
                    change(SCOPE_DATABASE, "engine", Some("Replicated"), None),
                    change(SCOPE_DATABASE, "x", None, None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER SETTINGS PROFILE `default` MODIFY SETTINGS max_threads = 8, log_comment = 'it\\'s'",
                "ALTER SETTINGS PROFILE `default` DROP SETTINGS max_block_size",
                "ALTER DATABASE `ventas` MODIFY SETTING materialized_postgresql_tables_list = 'a,b'",
            ]
        );
        let config = s.warnings.iter().find(|w| w.contains("config.d/")).unwrap();
        assert!(config.contains(
            "<clickhouse>\n  <logger>\n    <level>information</level>\n    <size>1000M</size>\n  </logger>\n  \
             <max_concurrent_queries>200</max_concurrent_queries>\n  <merge_tree>\n    \
             <parts_to_throw_insert>600</parts_to_throw_insert>\n  </merge_tree>\n</clickhouse>"
        ));
        assert!(s.warnings.iter().any(|w| w.contains("reiniciar")
            && w.contains("logger.level, logger.size, keep_alive_timeout")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("quitalos de config.xml") && w.contains("keep_alive_timeout")));
        assert!(s.warnings.iter().any(
            |w| w.contains("<profiles>\n    <default>\n      <log_comment>it's</log_comment>")
        ));
        assert!(s.warnings.iter().any(|w| w.contains("motor de la base")));
        assert!(s.warnings.iter().any(|w| w.contains("«x» de la base")));
    }

    #[test]
    fn proton_gets_the_users_file() {
        let s = script(
            Flavor::Timeplus,
            &SettingsChanges {
                database: Some("d".into()),
                settings: vec![
                    change(SCOPE_SERVER, "max_threads", Some("4"), Some(false)),
                    change(SCOPE_SERVER, "max_block_size", None, Some(false)),
                    change(SCOPE_DATABASE, "x", Some("1"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("users.d/") && w.contains("<max_threads>4</max_threads>")));
        assert!(s.warnings.iter().any(|w| w.contains("max_block_size")));
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("Proton no tiene ALTER DATABASE")));
    }

    #[test]
    fn names_that_cant_be_set_are_left_out() {
        let s = script(
            Flavor::ClickHouse,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "max threads; DROP", Some("1"), None),
                    change(SCOPE_SERVER, "config.a/b", Some("1"), None),
                    change(SCOPE_SERVER, "config.x", Some("<&>"), None),
                    change(SCOPE_DATABASE, "y", Some("1"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        assert_eq!(
            s.warnings
                .iter()
                .filter(|w| w.contains("quedó afuera"))
                .count(),
            3
        );
        assert!(s
            .warnings
            .iter()
            .any(|w| w.contains("<x>&lt;&amp;&gt;</x>")));
    }

    #[test]
    fn kinds_units_secrets_and_hosts() {
        assert_eq!(kind("Bool"), Some("bool"));
        assert_eq!(kind("UInt64"), Some("integer"));
        assert_eq!(kind("Seconds"), Some("real"));
        assert_eq!(kind("LoadBalancing"), Some("enum"));
        assert_eq!(kind("MaxThreads"), Some("string"));
        assert_eq!(unit("receive_timeout", "Seconds"), Some("s"));
        assert_eq!(unit("max_bytes_before_external_sort", "UInt64"), None);
        assert_eq!(
            unit("unique_key_index_cache_size_bytes", "UInt64"),
            Some("B")
        );
        assert_eq!(unit("log_comment_bytes", "String"), None);
        assert!(secret("ai_function_text_default_credentials", "String"));
        assert!(secret("kafka_schema_registry_credentials", "String"));
        assert!(!secret("display_secrets_in_show_and_select", "Bool"));
        assert!(!secret(
            "openSSL.server.privateKeyPassphraseHandler.name",
            "String"
        ));
        assert!(host_specific("tmp_path"));
        assert!(host_specific("logger.log"));
        assert!(!host_specific("logger.level"));
        assert!(host_specific("openSSL.server.certificateFile"));
        assert!(host_specific("interserver_http_port"));
        assert!(host_specific("config-file"));
        assert!(!host_specific("max_concurrent_queries"));
        assert_eq!(auto_value("auto(18)".into()), "auto");
        assert_eq!(auto_value("4".into()), "4");
    }
}
