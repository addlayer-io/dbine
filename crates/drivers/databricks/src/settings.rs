//! "Comparar configuración" (docs/config-compare.md) on Databricks SQL.
//!
//! - **SQL warehouse** (`GET /api/2.0/sql/warehouses/{id}`): size, scaling,
//!   auto stop, Photon, serverless, type, channel, statement timeout and
//!   tags, as `warehouse.*`. The edition is the warehouse's kind
//!   (Serverless, Pro, Classic).
//! - **SQL parameters** (`SET -v`): what a new session sees, that is the
//!   system defaults with the workspace's SQL configuration on top (every
//!   statement of the Statement Execution API is its own session). The
//!   documented ones carry their system default; a documented one `SET -v`
//!   doesn't list is read with `SET <name>`.
//! - **Workspace** (`GET /api/2.0/sql/config/warehouses`, workspace admins
//!   only, else a note): which SQL parameters it sets for every warehouse,
//!   the security policy, the data access configuration (sealed when it can
//!   hold a credential) and the warehouse types enabled, as `workspace.*`.
//! - **Database** (a Unity Catalog catalog, `DESCRIBE CATALOG EXTENDED`):
//!   predictive optimization, the owner and the facts SQL can't change.
//! - **Script:** `ALTER CATALOG … PREDICTIVE OPTIMIZATION` and `… OWNER TO`.
//!   The warehouse's and the workspace's settings change through the REST
//!   API or the admin pages, not SQL: warnings with the request to send.
//!   A SQL warehouse installs no extensions.

use crate::health::escape;
use crate::DatabricksSession;
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Error, Result, SyncScript};
use serde_json::{json, Map, Value as Json};

/// One of Databricks SQL's documented parameters.
struct Param {
    name: &'static str,
    /// The system default.
    default: Option<&'static str>,
    /// Whether the workspace sets it for every warehouse (else only `SET`
    /// in a session).
    global: bool,
    kind: &'static str,
    unit: Option<&'static str>,
    about: &'static str,
}

const fn param(
    name: &'static str,
    default: Option<&'static str>,
    global: bool,
    kind: &'static str,
    unit: Option<&'static str>,
    about: &'static str,
) -> Param {
    Param {
        name,
        default,
        global,
        kind,
        unit,
        about,
    }
}

/// The documented parameters (docs: "Configuration parameters").
const PARAMETERS: &[Param] = &[
    param(
        "ANSI_MODE",
        Some("true"),
        true,
        "bool",
        None,
        "Strict ANSI SQL behavior for functions and casts.",
    ),
    param(
        "LEGACY_TIME_PARSER_POLICY",
        Some("EXCEPTION"),
        true,
        "enum",
        None,
        "How dates and timestamps are parsed and formatted.",
    ),
    param(
        "MAX_FILE_PARTITION_BYTES",
        Some("128m"),
        false,
        "string",
        None,
        "The most bytes packed into one partition when reading files.",
    ),
    param(
        "PATH",
        None,
        true,
        "string",
        None,
        "The schema search path for unqualified names.",
    ),
    param(
        "READ_ONLY_EXTERNAL_METASTORE",
        Some("false"),
        true,
        "bool",
        None,
        "Whether an external metastore is read-only.",
    ),
    param(
        "STATEMENT_TIMEOUT",
        Some("172800"),
        true,
        "integer",
        Some("s"),
        "Statement timeout in seconds.",
    ),
    param(
        "TIMEZONE",
        Some("UTC"),
        true,
        "string",
        None,
        "The local time zone.",
    ),
    param(
        "USE_CACHED_RESULT",
        Some("true"),
        false,
        "bool",
        None,
        "Whether results are cached and reused.",
    ),
];

fn documented(name: &str) -> Option<&'static Param> {
    PARAMETERS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
}

/// What can't be read becomes a note; a lost connection is an error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if !e.is_query() && !matches!(e, Error::AuthFailed(_)) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {e}"));
    Ok(())
}

/// A key whose value may hold a credential (`…ConnectionPassword`,
/// `fs.azure.account.key.…`, a SAS token).
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "secret",
        "token",
        "credential",
        "account.key",
        "access.key",
        "accesskey",
        "private.key",
        "privatekey",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// A name's words, lowercase: split at punctuation and at camelCase
/// (`ConnectionURL` → `connection`, `url`).
fn words(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in name.split(|c: char| !c.is_ascii_alphanumeric()) {
        let chars: Vec<char> = part.chars().collect();
        let mut word = String::new();
        for (i, &c) in chars.iter().enumerate() {
            let upper = c.is_ascii_uppercase();
            let after_lower = i > 0 && chars[i - 1].is_ascii_lowercase();
            let before_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            let after_upper = i > 0 && chars[i - 1].is_ascii_uppercase();
            if upper && !word.is_empty() && (after_lower || (after_upper && before_lower)) {
                out.push(std::mem::take(&mut word));
            }
            word.push(c.to_ascii_lowercase());
        }
        if !word.is_empty() {
            out.push(word);
        }
    }
    out
}

/// A key whose value names this workspace's own places (a metastore URL,
/// a storage account, a region, an id).
fn host_specific(name: &str) -> bool {
    words(name).iter().any(|w| {
        [
            "url",
            "uri",
            "endpoint",
            "region",
            "account",
            "host",
            "hostname",
            "storage",
            "location",
            "root",
            "path",
            "dir",
            "metastore",
            "connection",
            "provider",
            "share",
            "arn",
            "id",
        ]
        .contains(&w.as_str())
    })
}

/// A value's kind when the engine doesn't say it.
fn infer_kind(v: &str) -> &'static str {
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        "bool"
    } else if v.parse::<i64>().is_ok() {
        "integer"
    } else if v.parse::<f64>().is_ok() {
        "real"
    } else {
        "string"
    }
}

/// JSON scalars as text (`true`, `4`, `"Medium"` → `Medium`).
fn text(v: &Json) -> Option<String> {
    match v {
        Json::String(s) => Some(s.clone()),
        Json::Bool(b) => Some(b.to_string()),
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The SQL warehouse's settings, as `warehouse.*`.
fn warehouse(w: &Json) -> Vec<Setting> {
    let mut out = Vec::new();
    let mut add = |name: &str, value: Option<String>, kind: &str, unit: Option<&str>| {
        let Some(value) = value else {
            return;
        };
        let mut s = Setting::server(format!("warehouse.{name}"), Some(value));
        s.category = Some("SQL warehouse".into());
        s.kind = Some(kind.into());
        s.unit = unit.map(str::to_string);
        s.source = Some("warehouse".into());
        s.host_specific = matches!(name, "name" | "instance_profile_arn");
        s.restart = (name == "statement_timeout").then_some(true);
        s.default = match name {
            "min_num_clusters" => Some("1".into()),
            "enable_photon" => Some("true".into()),
            _ => None,
        };
        out.push(s);
    };
    let get = |k: &str| w.get(k).and_then(text);
    add("name", get("name"), "string", None);
    add("cluster_size", get("cluster_size"), "enum", None);
    add("min_num_clusters", get("min_num_clusters"), "integer", None);
    add("max_num_clusters", get("max_num_clusters"), "integer", None);
    add(
        "auto_stop_mins",
        get("auto_stop_mins"),
        "integer",
        Some("min"),
    );
    add("enable_photon", get("enable_photon"), "bool", None);
    add(
        "enable_serverless_compute",
        get("enable_serverless_compute"),
        "bool",
        None,
    );
    add("warehouse_type", get("warehouse_type"), "enum", None);
    add(
        "spot_instance_policy",
        get("spot_instance_policy"),
        "enum",
        None,
    );
    add(
        "channel",
        w.pointer("/channel/name").and_then(text),
        "enum",
        None,
    );
    add(
        "channel.dbsql_version",
        w.pointer("/channel/dbsql_version").and_then(text),
        "string",
        None,
    );
    add(
        "statement_timeout",
        get("statement_timeout"),
        "integer",
        Some("s"),
    );
    add("max_dbu", get("max_dbu"), "integer", None);
    add(
        "instance_profile_arn",
        get("instance_profile_arn"),
        "string",
        None,
    );
    for t in w
        .pointer("/tags/custom_tags")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(k) = t.get("key").and_then(Json::as_str) {
            add(
                &format!("tag.{k}"),
                Some(t.get("value").and_then(text).unwrap_or_default()),
                "string",
                None,
            );
        }
    }
    out
}

/// "Databricks SQL Serverless / Pro / Classic", from the warehouse.
fn edition(w: &Json) -> Option<String> {
    if w.get("enable_serverless_compute").and_then(Json::as_bool) == Some(true) {
        return Some("SQL Serverless".into());
    }
    Some(match w.get("warehouse_type")?.as_str()? {
        "PRO" => "SQL Pro".into(),
        "CLASSIC" => "SQL Classic".into(),
        "TYPE_UNSPECIFIED" | "" => return None,
        other => format!("SQL {other}"),
    })
}

/// A SQL parameter as `SET` reports it.
fn parameter(name: &str, value: Option<String>, meaning: Option<String>) -> Setting {
    let doc = documented(name);
    let mut s = Setting::server(name, value);
    s.restart = Some(false);
    match doc {
        Some(p) => {
            s.category = Some("SQL parameters".into());
            s.kind = Some(p.kind.into());
            s.unit = p.unit.map(str::to_string);
            s.default = p.default.map(str::to_string);
            s.description = meaning.or_else(|| Some(p.about.into()));
            // Only a session sets it: the workspace can't make it equal.
            s.read_only = !p.global;
        }
        None => {
            // Spark's own: Databricks SQL doesn't let them change.
            s.category = Some("Spark SQL".into());
            s.kind = s.value.as_deref().map(|v| infer_kind(v).to_string());
            s.description = meaning;
            s.read_only = true;
            s.host_specific = host_specific(name);
        }
    }
    if secret(name) {
        s.seal();
    }
    s
}

/// The workspace's SQL configuration (`GET /api/2.0/sql/config/warehouses`):
/// its own settings as `workspace.*`, and the SQL parameters it sets.
fn workspace(c: &Json) -> (Vec<Setting>, Vec<(String, String)>) {
    let mut out = Vec::new();
    let mut add = |name: String, value: Option<String>, kind: &str| {
        let Some(value) = value else {
            return;
        };
        let mut s = Setting::server(format!("workspace.{name}"), Some(value));
        s.category = Some("Workspace (SQL warehouses)".into());
        s.kind = Some(kind.into());
        s.source = Some("workspace".into());
        s.restart = Some(false);
        s.host_specific = host_specific(&name);
        if secret(&name) {
            s.seal();
        }
        out.push(s);
    };
    add(
        "security_policy".into(),
        c.get("security_policy").and_then(text),
        "enum",
    );
    add(
        "channel".into(),
        c.pointer("/channel/name").and_then(text),
        "enum",
    );
    add(
        "channel.dbsql_version".into(),
        c.pointer("/channel/dbsql_version").and_then(text),
        "string",
    );
    add(
        "instance_profile_arn".into(),
        c.get("instance_profile_arn").and_then(text),
        "string",
    );
    add(
        "google_service_account".into(),
        c.get("google_service_account").and_then(text),
        "string",
    );
    for t in c
        .get("enabled_warehouse_types")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(ty) = t.get("warehouse_type").and_then(Json::as_str) {
            add(
                format!("enabled_warehouse_types.{ty}"),
                t.get("enabled").and_then(text),
                "bool",
            );
        }
    }
    let pairs = |v: Option<&Json>| -> Vec<(String, String)> {
        v.and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some((
                    p.get("key")?.as_str()?.to_string(),
                    p.get("value").and_then(text).unwrap_or_default(),
                ))
            })
            .collect()
    };
    for (k, v) in pairs(c.get("data_access_config")) {
        add(format!("data_access.{k}"), Some(v), "string");
    }
    let mut sql = pairs(c.pointer("/sql_configuration_parameters/configuration_pairs"));
    // Older workspaces answer it as `global_param`.
    for (k, v) in pairs(c.pointer("/global_param/configuration_pairs")) {
        if !sql.iter().any(|(n, _)| n.eq_ignore_ascii_case(&k)) {
            sql.push((k, v));
        }
    }
    (out, sql)
}

/// Where each SQL parameter's value comes from: the workspace when its
/// configuration says so (or, unread, when the value isn't the documented
/// default), else the system default.
fn sources(params: &mut Vec<Setting>, pairs: Option<&[(String, String)]>) {
    if let Some(pairs) = pairs {
        for (k, v) in pairs {
            match params.iter_mut().find(|p| p.name.eq_ignore_ascii_case(k)) {
                Some(p) => p.source = Some("workspace".into()),
                None => {
                    let mut p = parameter(k, Some(v.clone()), None);
                    p.source = Some("workspace".into());
                    params.push(p);
                }
            }
        }
    }
    for p in params.iter_mut().filter(|p| p.source.is_none()) {
        p.source = match (&p.value, &p.default) {
            _ if pairs.is_some() => Some("default".into()),
            (Some(v), Some(d)) if v.eq_ignore_ascii_case(d) => Some("default".into()),
            (Some(_), Some(_)) => Some("workspace".into()),
            _ => None,
        };
    }
}

/// `DESCRIBE CATALOG EXTENDED`'s row as a setting of the database: the
/// editable ones and the facts (read-only).
fn catalog_row(info: &str, value: &str) -> Option<Setting> {
    let lower = info.trim().to_ascii_lowercase();
    if value.is_empty()
        || matches!(lower.as_str(), "catalog name" | "comment")
        || lower.contains("created")
        || lower.contains("updated")
    {
        return None;
    }
    let mut name = String::new();
    for c in lower.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('_') {
            name.push('_');
        }
    }
    let name = name.trim_end_matches('_').to_string();
    let mut s = Setting::database(name.clone(), Some(value.to_string()));
    s.category = Some("Catalog".into());
    s.restart = Some(false);
    match name.as_str() {
        "predictive_optimization" => {
            // `ENABLE (inherited from METASTORE …)`: the value in force,
            // and where it comes from.
            let up = value.to_ascii_uppercase();
            s.value = Some(
                if up.starts_with("DISABLE") {
                    "DISABLE"
                } else if up.starts_with("ENABLE") {
                    "ENABLE"
                } else {
                    value
                }
                .to_string(),
            );
            s.kind = Some("enum".into());
            s.source = Some(if up.contains("INHERITED") {
                "metastore".into()
            } else {
                "catalog".into()
            });
            s.description = Some(
                "Compacts, clusters and vacuums the catalog's managed tables automatically.".into(),
            );
        }
        "owner" => {
            s.kind = Some("string".into());
            s.host_specific = true;
        }
        _ => {
            s.kind = Some("string".into());
            s.read_only = true;
            s.host_specific = host_specific(&name);
        }
    }
    if secret(&name) {
        s.seal();
    }
    Some(s)
}

pub(crate) async fn read(
    s: &mut DatabricksSession,
    database: Option<&str>,
) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let mut channel_version = None;
    match s
        .api
        .get(&format!(
            "/api/2.0/sql/warehouses/{}",
            escape(&s.warehouse)
        ))
        .await
    {
        Ok(w) => {
            out.edition = edition(&w);
            channel_version = w.pointer("/channel/dbsql_version").and_then(text);
            out.settings.extend(warehouse(&w));
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudo leer la configuración del SQL warehouse (hace falta el permiso CAN_VIEW o más)",
        )?,
    }

    match s
        .text_rows("SELECT current_version().dbsql_version", &[])
        .await
    {
        Ok(rows) => {
            if let Some(v) = rows
                .into_iter()
                .next()
                .and_then(|r| r.into_iter().next().flatten())
            {
                out.version = v;
            }
        }
        Err(e) => note(&mut out, e, "No se pudo leer la versión de Databricks SQL")?,
    }
    if out.version.is_empty() {
        out.version = channel_version.unwrap_or_else(|| "Databricks SQL".into());
    }

    let mut params = Vec::new();
    let mut listed = false;
    match s.named_rows("SET -v").await {
        Ok(rows) => {
            listed = true;
            for r in rows {
                if let Some(k) = r.get("key") {
                    params.push(parameter(
                        k,
                        r.get("value").cloned(),
                        r.get("meaning").filter(|m| !m.is_empty()).cloned(),
                    ));
                }
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los parámetros SQL (SET -v)",
        )?,
    }
    if listed {
        // A documented parameter `SET -v` leaves out, on its own.
        for name in PARAMETERS.iter().map(|p| p.name) {
            if params.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
                continue;
            }
            match s.named_rows(&format!("SET {name}")).await {
                Ok(rows) => {
                    if let Some(v) = rows.first().and_then(|r| r.get("value")) {
                        params.push(parameter(name, Some(v.clone()), None));
                    }
                }
                Err(e) if e.is_query() => {}
                Err(e) => return Err(e),
            }
        }
    }

    let mut pairs = None;
    match s.api.get("/api/2.0/sql/config/warehouses").await {
        Ok(c) => {
            let (own, sql) = workspace(&c);
            out.settings.extend(own);
            pairs = Some(sql);
        }
        Err(e) => note(
            &mut out,
            e,
            "La configuración SQL del workspace (los parámetros que pone a todos los warehouses, \
             la política de seguridad y el acceso a datos) solo la lee un administrador del workspace",
        )?,
    }
    sources(&mut params, pairs.as_deref());
    out.settings.extend(params);

    if let Some(db) = database.filter(|d| !d.is_empty()) {
        let sql = format!(
            "DESCRIBE CATALOG EXTENDED {}",
            quote_ident(Quote::Backtick, db)
        );
        match s.named_rows(&sql).await {
            Ok(rows) => out.settings.extend(
                rows.iter()
                    .filter_map(|r| catalog_row(r.get("info_name")?, r.get("info_value")?)),
            ),
            Err(e) => note(
                &mut out,
                e,
                &format!("No se pudo leer la configuración del catálogo «{db}»"),
            )?,
        }
    }
    Ok(out)
}

/// A warehouse field's value in the edit request's JSON.
fn warehouse_value(field: &str, v: &str) -> Option<Json> {
    match field {
        "min_num_clusters" | "max_num_clusters" | "auto_stop_mins" | "statement_timeout"
        | "max_dbu" => v.trim().parse::<i64>().ok().map(Json::from),
        "enable_photon" | "enable_serverless_compute" => v
            .trim()
            .to_ascii_lowercase()
            .parse::<bool>()
            .ok()
            .map(Json::from),
        "cluster_size" | "warehouse_type" | "spot_instance_policy" => Some(json!(v)),
        _ => None,
    }
}

/// The statements that give the catalog `changes`; the warehouse's and the
/// workspace's changes as warnings with the request to send.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut edit = Map::new();
    let mut tags = Vec::new();
    let mut set_pairs = Map::new();
    let mut unset_pairs = Vec::new();
    let mut workspace = Vec::new();
    let mut owner = None;
    for c in &changes.settings {
        let name = c.name.as_str();
        let value = c.value.as_deref();
        match c.scope.as_str() {
            SCOPE_DATABASE => {
                let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) else {
                    out.warnings.push(format!(
                        "«{name}» es del catálogo y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                };
                let cat = quote_ident(Quote::Backtick, db);
                match name {
                    "predictive_optimization" => {
                        let v = value.unwrap_or("INHERIT").trim().to_ascii_uppercase();
                        if matches!(v.as_str(), "ENABLE" | "DISABLE" | "INHERIT") {
                            out.statements
                                .push(format!("ALTER CATALOG {cat} {v} PREDICTIVE OPTIMIZATION"));
                        } else {
                            out.warnings.push(format!(
                                "Optimización predictiva: «{v}» no es ENABLE, DISABLE ni INHERIT: quedó afuera."
                            ));
                        }
                    }
                    "owner" => match value.map(str::trim).filter(|v| !v.is_empty()) {
                        Some(v) => {
                            owner = Some(format!(
                                "ALTER CATALOG {cat} OWNER TO {}",
                                quote_ident(Quote::Backtick, v)
                            ));
                            out.warnings.push(
                                "ALTER CATALOG … OWNER TO pasa el catálogo a otro dueño: si no sos \
                                 admin del metastore ni formás parte del nuevo dueño, podés perder \
                                 el permiso de modificarlo."
                                    .into(),
                            );
                        }
                        None => out
                            .warnings
                            .push("Un catálogo siempre tiene dueño: «owner» quedó afuera.".into()),
                    },
                    _ => out.warnings.push(format!(
                        "«{name}» del catálogo no cambia por SQL (se elige al crearlo): quedó afuera."
                    )),
                }
            }
            SCOPE_SERVER => {
                if let Some(field) = name.strip_prefix("warehouse.") {
                    if let Some(tag) = field.strip_prefix("tag.") {
                        tags.push(match value {
                            Some(v) => format!("{tag}={v}"),
                            None => format!("sin {tag}"),
                        });
                        continue;
                    }
                    match (field, value) {
                        ("name" | "instance_profile_arn", _) => out.warnings.push(format!(
                            "«{name}» es propio de este warehouse: quedó afuera."
                        )),
                        ("channel", Some(v)) => {
                            let ch = edit.entry("channel").or_insert_with(|| json!({}));
                            ch["name"] = json!(v);
                        }
                        ("channel.dbsql_version", Some(v)) => {
                            let ch = edit.entry("channel").or_insert_with(|| json!({}));
                            ch["dbsql_version"] = json!(v);
                        }
                        ("statement_timeout", None) => {
                            edit.insert("statement_timeout".into(), json!(0));
                        }
                        (f, Some(v)) => match warehouse_value(f, v) {
                            Some(j) => {
                                edit.insert(f.into(), j);
                            }
                            None => out.warnings.push(format!(
                                "«{name}» = «{v}» no es un valor válido del warehouse: quedó afuera."
                            )),
                        },
                        (_, None) => out.warnings.push(format!(
                            "«{name}» no se puede quitar del warehouse: quedó afuera."
                        )),
                    }
                } else if let Some(field) = name.strip_prefix("workspace.") {
                    if secret(field) {
                        workspace.push(format!(
                            "{field}: puede tener una credencial y su valor no se copia; ponelo a mano"
                        ));
                    } else {
                        workspace.push(match value {
                            Some(v) => format!("{field} = {v}"),
                            None => format!("{field}: quitarlo"),
                        });
                    }
                } else {
                    let global = documented(name).map(|d| d.global);
                    match global {
                        Some(false) => out.warnings.push(format!(
                            "«{name}» solo se pone por sesión (SET {name} = …), no para todos los \
                             warehouses: quedó afuera."
                        )),
                        None if name.to_ascii_lowercase().starts_with("spark.") => {
                            out.warnings.push(format!(
                                "Databricks SQL no deja cambiar «{name}» (solo los parámetros SQL \
                                 documentados): quedó afuera."
                            ))
                        }
                        _ => match value {
                            Some(v) => {
                                set_pairs.insert(name.to_string(), json!(v));
                            }
                            None => unset_pairs.push(name.to_string()),
                        },
                    }
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    out.statements.extend(owner);

    if !edit.is_empty() || !tags.is_empty() {
        let mut w = String::from(
            "El SQL warehouse no cambia por SQL: cambialo en Compute → SQL warehouses → Editar, o \
             con la API REST",
        );
        if !edit.is_empty() {
            w.push_str(&format!(
                ": POST /api/2.0/sql/warehouses/<id>/edit con {}",
                Json::Object(edit.clone())
            ));
        }
        w.push('.');
        if !tags.is_empty() {
            w.push_str(&format!(
                " Etiquetas: {}. Van completas en tags.custom_tags (la lista reemplaza a la actual).",
                tags.join(", ")
            ));
        }
        if edit.contains_key("statement_timeout") {
            w.push_str(" Con el warehouse encendido, cambiar statement_timeout lo reinicia.");
        }
        out.warnings.push(w);
    }
    if !set_pairs.is_empty() || !unset_pairs.is_empty() {
        let mut w = String::from(
            "Los parámetros SQL de todos los warehouses se ponen en la configuración SQL del \
             workspace (Settings → Compute → SQL warehouses → SQL Configuration Parameters, solo \
             administradores) o con PUT /api/2.0/sql/config/warehouses, que reemplaza toda la \
             configuración: leela con GET y mandala completa",
        );
        if !set_pairs.is_empty() {
            let list: Vec<Json> = set_pairs
                .iter()
                .map(|(k, v)| json!({ "key": k, "value": v }))
                .collect();
            w.push_str(&format!(
                ", con estos pares en sql_configuration_parameters.configuration_pairs: {}",
                Json::Array(list)
            ));
        }
        if !unset_pairs.is_empty() {
            w.push_str(&format!(", sin {}", unset_pairs.join(", ")));
        }
        w.push_str(
            ". Un SET en una sesión no queda: la API de sentencias abre una sesión por sentencia.",
        );
        out.warnings.push(w);
    }
    if !workspace.is_empty() {
        out.warnings.push(format!(
            "La configuración del workspace no cambia por SQL: cambiala en Settings → Compute → \
             SQL warehouses (solo administradores) o con PUT /api/2.0/sql/config/warehouses, que \
             reemplaza toda la configuración (leela con GET y mandala completa): {}.",
            workspace.join("; ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: un SQL warehouse no instala extensiones: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::tests::{serve, session};
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};
    use std::sync::Arc;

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
    fn catalog_statements_and_api_warnings() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(SCOPE_DATABASE, "owner", Some("data eng")),
                change(SCOPE_DATABASE, "predictive_optimization", Some("disable")),
                change(SCOPE_DATABASE, "storage_root", Some("s3://x")),
                change(SCOPE_SERVER, "warehouse.cluster_size", Some("Large")),
                change(SCOPE_SERVER, "warehouse.max_num_clusters", Some("4")),
                change(SCOPE_SERVER, "warehouse.enable_photon", Some("false")),
                change(SCOPE_SERVER, "warehouse.statement_timeout", Some("3600")),
                change(
                    SCOPE_SERVER,
                    "warehouse.channel",
                    Some("CHANNEL_NAME_PREVIEW"),
                ),
                change(SCOPE_SERVER, "warehouse.tag.team", Some("sales")),
                change(SCOPE_SERVER, "warehouse.name", Some("prod")),
                change(SCOPE_SERVER, "ANSI_MODE", Some("false")),
                change(SCOPE_SERVER, "TIMEZONE", None),
                change(SCOPE_SERVER, "USE_CACHED_RESULT", Some("false")),
                change(SCOPE_SERVER, "spark.sql.shuffle.partitions", Some("8")),
                change(
                    SCOPE_SERVER,
                    "workspace.security_policy",
                    Some("DATA_ACCESS_CONTROL"),
                ),
                change(
                    SCOPE_SERVER,
                    "workspace.data_access.spark.hadoop.javax.jdo.option.ConnectionPassword",
                    None,
                ),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "x".into(),
                kind: "library".into(),
                version: None,
                action: EXTENSION_INSTALL.into(),
            }],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "ALTER CATALOG `ventas` DISABLE PREDICTIVE OPTIMIZATION",
                "ALTER CATALOG `ventas` OWNER TO `data eng`",
            ]
        );
        let has = |needle: &str| {
            assert!(
                s.warnings.iter().any(|w| w.contains(needle)),
                "{needle}: {:#?}",
                s.warnings
            )
        };
        has("«storage_root» del catálogo no cambia");
        has("POST /api/2.0/sql/warehouses/<id>/edit con {");
        // The JSON's key order depends on serde_json's features.
        for field in [
            r#""channel":{"name":"CHANNEL_NAME_PREVIEW"}"#,
            r#""cluster_size":"Large""#,
            r#""enable_photon":false"#,
            r#""max_num_clusters":4"#,
            r#""statement_timeout":3600"#,
        ] {
            has(field);
        }
        has("Etiquetas: team=sales");
        has("lo reinicia");
        has("«warehouse.name» es propio");
        has(r#"configuration_pairs: [{"key":"ANSI_MODE","value":"false"}], sin TIMEZONE"#);
        has("«USE_CACHED_RESULT» solo se pone por sesión");
        has("no deja cambiar «spark.sql.shuffle.partitions»");
        has("security_policy = DATA_ACCESS_CONTROL");
        has("ConnectionPassword: puede tener una credencial");
        has("«x»: un SQL warehouse no instala extensiones");
    }

    #[test]
    fn catalog_rows() {
        let p = catalog_row(
            "Predictive Optimization",
            "ENABLE (inherited from METASTORE metastore_aws_us_west_2)",
        )
        .unwrap();
        assert_eq!(p.value.as_deref(), Some("ENABLE"));
        assert_eq!(p.source.as_deref(), Some("metastore"));
        assert!(!p.read_only);
        let root = catalog_row("Storage Root", "s3://bucket/x").unwrap();
        assert_eq!(root.name, "storage_root");
        assert!(root.read_only && root.host_specific);
        assert!(catalog_row("Created Time", "x").is_none());
        assert!(catalog_row("Catalog Name", "main").is_none());
        assert_eq!(
            catalog_row("Isolation Mode", "OPEN").unwrap().name,
            "isolation_mode"
        );
        assert_eq!(
            words("javax.jdo.option.ConnectionURL"),
            ["javax", "jdo", "option", "connection", "url"]
        );
        assert!(host_specific("Metastore Id"));
        assert!(!host_specific("security_policy"));
        assert!(!host_specific("spark.sql.legacy.warnings"));
    }

    fn done(columns: &[&str], rows: Json) -> String {
        let cols: Vec<Json> = columns
            .iter()
            .map(|c| json!({ "name": c, "type_name": "STRING" }))
            .collect();
        json!({
            "statement_id": "s",
            "status": { "state": "SUCCEEDED" },
            "manifest": { "schema": { "columns": cols } },
            "result": { "data_array": rows },
        })
        .to_string()
    }

    fn server(admin: bool) -> crate::transfer::tests::Handler {
        Arc::new(move |m, p, body| {
            match (m, p) {
            ("GET", "/api/2.0/sql/warehouses/w") => (
                200,
                json!({
                    "id": "w", "name": "analytics", "cluster_size": "Medium",
                    "min_num_clusters": 1, "max_num_clusters": 4, "auto_stop_mins": 10,
                    "enable_photon": true, "enable_serverless_compute": false,
                    "warehouse_type": "PRO", "spot_instance_policy": "COST_OPTIMIZED",
                    "channel": { "name": "CHANNEL_NAME_CURRENT" }, "statement_timeout": 3600,
                    "tags": { "custom_tags": [{ "key": "team", "value": "sales" }] },
                    "state": "RUNNING",
                })
                .to_string(),
            ),
            ("GET", "/api/2.0/sql/config/warehouses") if admin => (
                200,
                json!({
                    "security_policy": "DATA_ACCESS_CONTROL",
                    "data_access_config": [
                        { "key": "spark.hadoop.javax.jdo.option.ConnectionURL", "value": "jdbc:mysql://meta:3306/m" },
                        { "key": "spark.hadoop.javax.jdo.option.ConnectionPassword", "value": "hunter2" },
                    ],
                    "sql_configuration_parameters": { "configuration_pairs": [
                        { "key": "ANSI_MODE", "value": "false" },
                        { "key": "STATEMENT_TIMEOUT", "value": "3600" },
                    ]},
                    "enabled_warehouse_types": [{ "warehouse_type": "CLASSIC", "enabled": false }],
                })
                .to_string(),
            ),
            ("GET", "/api/2.0/sql/config/warehouses") => {
                (403, r#"{"message":"Only admins"}"#.into())
            }
            ("POST", "/api/2.0/sql/statements") => {
                let sql = serde_json::from_str::<Json>(body).unwrap()["statement"]
                    .as_str()
                    .unwrap()
                    .to_string();
                let answer = match sql.as_str() {
                    "SELECT current_version().dbsql_version" => {
                        done(&["v"], json!([["2026.35"]]))
                    }
                    "SET -v" => done(
                        &["key", "value", "meaning", "Since version"],
                        json!([
                            ["ANSI_MODE", "false", "Strict ANSI.", null],
                            ["TIMEZONE", "UTC", null, null],
                            ["spark.sql.shuffle.partitions", "auto", "Shuffle partitions.", "1.0"],
                        ]),
                    ),
                    "SET STATEMENT_TIMEOUT" => {
                        done(&["key", "value"], json!([["STATEMENT_TIMEOUT", "3600"]]))
                    }
                    "DESCRIBE CATALOG EXTENDED `main`" => done(
                        &["info_name", "info_value"],
                        json!([
                            ["Catalog Name", "main"],
                            ["Owner", "admins"],
                            ["Predictive Optimization", "DISABLE"],
                            ["Storage Root", "s3://b/main"],
                        ]),
                    ),
                    _ => json!({
                        "statement_id": "s",
                        "status": { "state": "FAILED", "error": { "message": "unknown" } },
                    })
                    .to_string(),
                };
                (200, answer)
            }
            _ => (404, r#"{"message":"unexpected"}"#.into()),
        }
        })
    }

    fn find<'a>(got: &'a ServerSettings, scope: &str, name: &str) -> &'a Setting {
        got.settings
            .iter()
            .find(|x| x.scope == scope && x.name == name)
            .unwrap_or_else(|| panic!("{scope} {name} missing: {:#?}", got.settings))
    }

    #[tokio::test]
    async fn reads_warehouse_parameters_workspace_and_catalog() {
        let mut s = session(serve(server(true)).await);
        let got = read(&mut s, Some("main")).await.unwrap();
        assert_eq!(got.version, "2026.35");
        assert_eq!(got.edition.as_deref(), Some("SQL Pro"));
        assert!(got.notes.is_empty(), "{:?}", got.notes);
        let stop = find(&got, SCOPE_SERVER, "warehouse.auto_stop_mins");
        assert_eq!(stop.value.as_deref(), Some("10"));
        assert_eq!(stop.unit.as_deref(), Some("min"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "warehouse.statement_timeout").restart,
            Some(true)
        );
        assert!(find(&got, SCOPE_SERVER, "warehouse.name").host_specific);
        assert_eq!(
            find(&got, SCOPE_SERVER, "warehouse.tag.team")
                .value
                .as_deref(),
            Some("sales")
        );
        // The workspace sets ANSI_MODE; TIMEZONE is the system default.
        let ansi = find(&got, SCOPE_SERVER, "ANSI_MODE");
        assert_eq!(ansi.source.as_deref(), Some("workspace"));
        assert_eq!(ansi.default.as_deref(), Some("true"));
        assert_eq!(ansi.kind.as_deref(), Some("bool"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "TIMEZONE").source.as_deref(),
            Some("default")
        );
        // Not in SET -v: read on its own.
        let timeout = find(&got, SCOPE_SERVER, "STATEMENT_TIMEOUT");
        assert_eq!(timeout.value.as_deref(), Some("3600"));
        assert_eq!(timeout.unit.as_deref(), Some("s"));
        assert_eq!(timeout.source.as_deref(), Some("workspace"));
        assert!(find(&got, SCOPE_SERVER, "spark.sql.shuffle.partitions").read_only);
        let password = find(
            &got,
            SCOPE_SERVER,
            "workspace.data_access.spark.hadoop.javax.jdo.option.ConnectionPassword",
        );
        assert_eq!(password.value, None);
        assert!(password.hash.is_some());
        assert!(
            find(
                &got,
                SCOPE_SERVER,
                "workspace.data_access.spark.hadoop.javax.jdo.option.ConnectionURL"
            )
            .host_specific
        );
        assert_eq!(
            find(
                &got,
                SCOPE_SERVER,
                "workspace.enabled_warehouse_types.CLASSIC"
            )
            .value
            .as_deref(),
            Some("false")
        );
        let po = find(&got, SCOPE_DATABASE, "predictive_optimization");
        assert_eq!(po.value.as_deref(), Some("DISABLE"));
        assert_eq!(po.source.as_deref(), Some("catalog"));
        assert!(find(&got, SCOPE_DATABASE, "storage_root").read_only);
        // One row per (scope, name).
        let mut names: Vec<_> = got.settings.iter().map(|x| (&x.scope, &x.name)).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
    }

    #[tokio::test]
    async fn without_admin_the_workspace_is_a_note() {
        let mut s = session(serve(server(false)).await);
        let got = read(&mut s, None).await.unwrap();
        assert_eq!(got.notes.len(), 1, "{:?}", got.notes);
        assert!(got.notes[0].contains("administrador del workspace"));
        assert!(got
            .settings
            .iter()
            .all(|x| !x.name.starts_with("workspace.")));
        // Unread, the source comes from the documented default.
        assert_eq!(
            find(&got, SCOPE_SERVER, "ANSI_MODE").source.as_deref(),
            Some("workspace")
        );
        assert_eq!(
            find(&got, SCOPE_SERVER, "TIMEZONE").source.as_deref(),
            Some("default")
        );
        assert!(got.settings.iter().all(|x| x.scope == SCOPE_SERVER));
    }
}
