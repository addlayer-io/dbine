//! "Comparar configuración" (docs/config-compare.md) on Elasticsearch,
//! OpenSearch and Open Distro:
//!
//! - **Version and edition:** `GET /` (`version.number`, the distribution
//!   and `build_flavor`), and on Elasticsearch the license level
//!   (`GET /_license`: Basic, Trial, Platinum, Enterprise).
//! - **Settings:** `GET /_cluster/settings?include_defaults=true&flat_settings=true`
//!   (`transient` wins over `persistent`, which wins over the node's own
//!   configuration and the built-in defaults) and `GET /_nodes/settings`,
//!   which tells which values come from each node's `elasticsearch.yml` /
//!   `opensearch.yml` or command line. A node setting whose value differs
//!   between nodes is host-specific. The API reports no units (values carry
//!   their own: `40mb`, `30s`, `85%`), no types and no descriptions; the
//!   kind is the JSON's (lists) or the value's (`true`/`false`, numbers).
//! - **Restart:** the API doesn't say which settings are dynamic. The
//!   node-level namespaces (`path.*`, `network.*`, `http.*`, `transport.*`,
//!   `discovery.*`, `thread_pool.*`, `node.*`, the security plugins…) are
//!   static: they change only in the configuration file and with a restart.
//!   `index.*` are each index's own (the defaults every index starts with):
//!   reported, never scripted.
//! - **Extensions:** the plugins of `_cat/plugins` with their versions.
//! - **Database:** the cluster has no level between it and its indices
//!   (its only "database" is `default`), so there are no database settings.
//! - **Script:** one `PUT /_cluster/settings` with a `persistent` value per
//!   setting (`null`: back to the default), so one the server refuses
//!   doesn't stop the rest. Static settings and plugins are warnings.
//!
//! Values that can hold a password, a key or a token are sealed.

use crate::json::J;
use crate::{EsSession, Flavor};
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use std::collections::BTreeMap;

/// The node configuration file of the flavor.
fn config_file(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::OpenSearch => "opensearch.yml",
        _ => "elasticsearch.yml",
    }
}

/// The plugin tool of the flavor.
fn plugin_tool(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::OpenSearch => "bin/opensearch-plugin",
        _ => "bin/elasticsearch-plugin",
    }
}

/// Namespaces of node-level settings: read from the configuration file at
/// start, refused by `PUT _cluster/settings` ("not dynamically updateable").
const STATIC: &[&str] = &[
    "bootstrap.",
    "path.",
    "node.",
    "network.",
    "http.",
    "transport.",
    "discovery.",
    "thread_pool.",
    "pidfile",
    "processors",
    "cluster.name",
    "cluster.initial_master_nodes",
    "cluster.initial_cluster_manager_nodes",
    "cluster.election.",
    "cluster.fault_detection.",
    "cluster.join.",
    "cluster.publish.",
    "gateway.expected_",
    "gateway.recover_after_",
    "indices.memory.",
    "indices.queries.cache.",
    "indices.requests.cache.size",
    "indices.fielddata.cache.size",
    "repositories.",
    "xpack.security.",
    "plugins.security.",
    "opendistro_security.",
    "script.allowed_types",
    "script.allowed_contexts",
    "cache.",
    "monitor.",
    "readiness.",
    "remote_cluster.",
    "remote_cluster_server.",
    "client.type",
];

/// Namespaces known to change at once with `PUT _cluster/settings`, inside
/// a static one above or on their own.
const DYNAMIC: &[&str] = &[
    "http.tracer.",
    "transport.tracer.",
    "cluster.routing.",
    "cluster.max_shards_per_node",
    "cluster.blocks.",
    "cluster.info.",
    "cluster.remote.",
    "cluster.indices.",
    "cluster.persistent_tasks.",
    "indices.recovery.",
    "indices.breaker.",
    "indices.lifecycle.",
    "logger.",
    "search.",
    "action.",
    "script.max_compilations_rate",
    "script.context.",
    "xpack.monitoring.collection.",
    "persistent_tasks.allocation.",
    "snapshot.max_concurrent_operations",
    "plugins.index_state_management.",
    "opendistro.index_state_management.",
    "plugins.query.",
    "knn.",
    "search_backpressure.",
];

fn prefixed(name: &str, list: &[&str]) -> bool {
    list.iter().any(|p| {
        if p.ends_with('.') || p.ends_with('_') {
            name.starts_with(p)
        } else {
            name == *p || name.starts_with(&format!("{p}."))
        }
    })
}

/// `Some(true)`: only the configuration file sets it (a restart);
/// `Some(false)`: `PUT _cluster/settings` changes it at once; `None`: the
/// API doesn't say.
pub(crate) fn restart(name: &str) -> Option<bool> {
    if name.starts_with("index.") {
        None
    } else if prefixed(name, DYNAMIC) {
        Some(false)
    } else if prefixed(name, STATIC) {
        Some(true)
    } else {
        None
    }
}

/// Paths, ports, addresses, names and hardware of this node or cluster.
pub(crate) fn host_specific(name: &str) -> bool {
    const EXACT: &[&str] = &[
        "cluster.name",
        "cluster.initial_master_nodes",
        "cluster.initial_cluster_manager_nodes",
        "discovery.seed_hosts",
        "discovery.zen.ping.unicast.hosts",
        "node.name",
        "node.id",
        "node.roles",
        "node.processors",
        "processors",
        "pidfile",
    ];
    if EXACT.contains(&name)
        || name.starts_with("path.")
        || name.starts_with("network.")
        || name.starts_with("node.attr.")
    {
        return true;
    }
    let last = name.rsplit('.').next().unwrap_or(name);
    let addressed = ["http.", "transport.", "remote_cluster.", "readiness."]
        .iter()
        .any(|p| name.starts_with(p));
    if addressed
        && matches!(
            last,
            "host" | "bind_host" | "publish_host" | "port" | "publish_port"
        )
    {
        return true;
    }
    // Certificates, keys and keystores are files of this host.
    (name.contains(".ssl.") && matches!(last, "key" | "certificate" | "certificate_authorities"))
        || name.ends_with(".path")
        || name.ends_with("_path")
}

/// A value that may hold a password, a key, a token or credentials in a URL.
pub(crate) fn secret(name: &str, value: Option<&str>) -> bool {
    let n = name.to_ascii_lowercase();
    let by_name = [
        "password",
        "passphrase",
        "secret",
        "credential",
        "access_key",
        "api_key",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n.ends_with(".token")
        || n.ends_with("_token");
    by_name || value.is_some_and(userinfo_url)
}

/// `scheme://user:pass@host`.
fn userinfo_url(v: &str) -> bool {
    v.split_once("://").is_some_and(|(_, rest)| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        authority
            .rsplit_once('@')
            .is_some_and(|(info, _)| info.contains(':'))
    })
}

/// A value as text and its kind (see [`value_of`]).
type ValueKind = (Option<String>, Option<String>);

/// A flat setting's JSON value as text and the kind it shows: arrays are
/// lists (comma-separated), `true`/`false` booleans, numbers integers or
/// reals. `null` has no value.
pub(crate) fn value_of(v: &J) -> ValueKind {
    match v {
        J::Null => (None, None),
        J::Arr(items) => (
            Some(items.iter().map(J::text).collect::<Vec<_>>().join(",")),
            Some("list".into()),
        ),
        J::Bool(b) => (Some(b.to_string()), Some("bool".into())),
        other => {
            let text = other.text();
            let kind = kind_of_text(&text);
            (Some(text), kind)
        }
    }
}

fn kind_of_text(text: &str) -> Option<String> {
    if text == "true" || text == "false" {
        Some("bool".into())
    } else if text.parse::<i64>().is_ok() {
        Some("integer".into())
    } else if !text.is_empty() && text.parse::<f64>().is_ok() && !text.contains(['e', 'E']) {
        Some("real".into())
    } else {
        None
    }
}

/// The settings of `GET /_cluster/settings?include_defaults=true&flat_settings=true`
/// and `GET /_nodes/settings?flat_settings=true` (`nodes`, when readable).
pub(crate) fn settings_from(cluster: &J, nodes: Option<&J>, file: &str) -> Vec<Setting> {
    struct Entry {
        value: Option<String>,
        kind: Option<String>,
        default: Option<String>,
        source: &'static str,
        uneven: bool,
    }
    let section = |name: &str| -> &[(String, J)] {
        cluster
            .get(name)
            .and_then(J::as_obj)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    };
    let mut all: BTreeMap<String, Entry> = BTreeMap::new();
    for (k, v) in section("defaults") {
        let (value, kind) = value_of(v);
        all.insert(
            k.clone(),
            Entry {
                default: value.clone(),
                value,
                kind,
                source: "default",
                uneven: false,
            },
        );
    }
    // Each node's own configuration: the configuration file and the
    // command line. The defaults above already show the answering node's.
    let mut per_node: BTreeMap<String, Vec<ValueKind>> = BTreeMap::new();
    let node_count = nodes
        .and_then(|n| n.get("nodes"))
        .and_then(J::as_obj)
        .map_or(0, |o| o.len());
    for (_, node) in nodes
        .and_then(|n| n.get("nodes"))
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        for (k, v) in node
            .get("settings")
            .and_then(J::as_obj)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            per_node.entry(k.clone()).or_default().push(value_of(v));
        }
    }
    for (k, values) in per_node {
        let uneven = values.len() < node_count || values.windows(2).any(|w| w[0].0 != w[1].0);
        let e = all.entry(k).or_insert_with(|| Entry {
            value: values[0].0.clone(),
            kind: values[0].1.clone(),
            default: None,
            source: "",
            uneven: false,
        });
        // The node's value isn't a built-in default.
        e.default = None;
        e.source = "node";
        e.uneven = uneven;
        if e.kind.is_none() {
            e.kind = values[0].1.clone();
        }
    }
    for (section_name, source) in [("persistent", "persistent"), ("transient", "transient")] {
        for (k, v) in section(section_name) {
            let (value, kind) = value_of(v);
            let e = all.entry(k.clone()).or_insert_with(|| Entry {
                value: None,
                kind: None,
                default: None,
                source,
                uneven: false,
            });
            e.value = value;
            // A list set as "a,b" comes back as a string: keep the list.
            if e.kind.as_deref() != Some("list") {
                e.kind = kind.or(e.kind.take());
            }
            e.source = source;
        }
    }
    all.into_iter()
        .map(|(name, e)| {
            let index = name.starts_with("index.");
            let mut s = Setting {
                scope: SCOPE_SERVER.into(),
                category: name.split('.').next().map(str::to_string),
                value: e.value,
                kind: e.kind,
                default: e.default,
                source: Some(if e.source == "node" { file } else { e.source }.to_string()),
                restart: restart(&name),
                // Each index's own: the cluster doesn't take them.
                read_only: index,
                host_specific: e.uneven || host_specific(&name),
                name,
                ..Default::default()
            };
            if secret(&s.name, s.value.as_deref()) {
                s.seal();
            }
            s
        })
        .collect()
}

/// The plugins of `GET /_cat/plugins?format=json`, once per name: the
/// versions the nodes have (more than one when they differ).
pub(crate) fn plugins_from(cat: &J) -> Vec<Extension> {
    let mut by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for p in cat.as_arr().unwrap_or(&[]) {
        let Some(name) = p.get("component").and_then(J::as_str) else {
            continue;
        };
        let versions = by_name.entry(name.to_string()).or_default();
        if let Some(v) = p.get("version").map(J::text).filter(|v| !v.is_empty()) {
            if !versions.contains(&v) {
                versions.push(v);
            }
        }
    }
    by_name
        .into_iter()
        .map(|(name, mut versions)| {
            versions.sort();
            Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: (!versions.is_empty()).then(|| versions.join(", ")),
                kind: "plugin".into(),
                status: None,
            }
        })
        .collect()
}

/// The license level as an edition: `basic` → `Basic`.
fn license_edition(license: &J) -> Option<String> {
    let t = license.at(&["license", "type"]).and_then(J::as_str)?;
    let mut c = t.chars();
    let first = c.next()?;
    Some(first.to_uppercase().chain(c).collect())
}

/// Turns an HTTP refusal into a note; a lost connection stays an error.
fn noted<T>(r: Result<T>, what: &str, notes: &mut Vec<String>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Error::Query(e)) => {
            notes.push(format!("No se pudo leer {what}: {e}"));
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

pub(crate) async fn read(s: &EsSession, _database: Option<&str>) -> Result<ServerSettings> {
    let flavor = s.flavor();
    let mut out = ServerSettings::default();
    let root = s.get_json("/").await?;
    out.version = root
        .at(&["version", "number"])
        .map(J::text)
        .unwrap_or_default();
    out.edition = match flavor {
        Flavor::OpenSearch => Some("OpenSearch".into()),
        Flavor::OpenDistro => Some("Open Distro for Elasticsearch".into()),
        Flavor::Elastic => {
            if root.at(&["version", "build_flavor"]).and_then(J::as_str) == Some("oss") {
                Some("OSS".into())
            } else {
                noted(s.get_json("/_license").await, "la licencia", &mut out.notes)?
                    .as_ref()
                    .and_then(license_edition)
            }
        }
    };
    let cluster = noted(
        s.get_json("/_cluster/settings?include_defaults=true&flat_settings=true")
            .await,
        "la configuración del clúster",
        &mut out.notes,
    )?;
    let nodes = noted(
        s.get_json("/_nodes/settings?flat_settings=true").await,
        "la configuración de los nodos",
        &mut out.notes,
    )?;
    if let Some(cluster) = &cluster {
        out.settings = settings_from(cluster, nodes.as_ref(), config_file(flavor));
    }
    if let Some(cat) = noted(
        s.get_json("/_cat/plugins?format=json&h=name,component,version")
            .await,
        "los plugins",
        &mut out.notes,
    )? {
        out.extensions = plugins_from(&cat);
    }
    Ok(out)
}

/// `v` as one word of a POSIX shell: as it is when no shell reads any of
/// its characters specially, otherwise in single quotes (a `'` written as
/// `'\''`). The values come from another cluster or a snapshot, and the
/// user may paste the plugin commands into a terminal.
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

/// A plugin's id as `_cat/plugins` gives it (`analysis-icu`,
/// `opensearch-knn`): letters, digits, `.`, `_` and `-`, starting with a
/// letter or a digit.
fn plugin_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The statements that give the cluster `changes`, in the console's syntax.
pub(crate) fn script(flavor: Flavor, changes: &SettingsChanges) -> Result<SyncScript> {
    let file = config_file(flavor);
    let mut out = SyncScript::default();
    let mut file_only = Vec::new();
    let mut unknown = false;
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            let why = if c.scope == SCOPE_DATABASE {
                format!("{} no tiene configuración por base", flavor.name())
            } else {
                format!("alcance «{}» desconocido", c.scope)
            };
            out.warnings.push(format!("«{name}»: {why}: quedó afuera."));
            continue;
        }
        if name.starts_with("index.") {
            out.warnings.push(format!(
                "«{name}» es de cada índice: se cambia en el índice (PUT /<índice>/_settings) o en su plantilla, no en el clúster: quedó afuera."
            ));
            continue;
        }
        let needs_restart = c.restart.or_else(|| restart(name));
        if needs_restart == Some(true) {
            file_only.push(name.to_string());
            continue;
        }
        if needs_restart.is_none() {
            unknown = true;
        }
        let value = match &c.value {
            Some(v) => J::Str(v.clone()),
            None => J::Null,
        };
        let body = J::Obj(vec![(
            "persistent".into(),
            J::Obj(vec![(name.to_string(), value)]),
        )]);
        out.statements
            .push(format!("PUT /_cluster/settings\n{}", body.pretty()));
    }
    if !file_only.is_empty() {
        out.warnings.push(format!(
            "Solo se cambian en {file} de cada nodo y con un reinicio: {}. Quedaron afuera.",
            file_only.join(", ")
        ));
    }
    if unknown {
        out.warnings.push(format!(
            "Si alguna de estas opciones no es dinámica, el servidor rechaza su PUT: entonces va en {file} de cada nodo, con un reinicio."
        ));
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "Los valores transient del destino, si los tiene, ganan sobre los persistent que pone este script. \
             En servicios administrados (Elastic Cloud, Amazon OpenSearch Service) algunas opciones solo se cambian desde su consola."
                .into(),
        );
    }
    let tool = plugin_tool(flavor);
    for e in &changes.extensions {
        // The name goes into a command line: one that isn't a plugin's id
        // never gets there.
        if !plugin_name(&e.name) {
            out.warnings.push(format!(
                "«{}» no es un nombre válido: quedó afuera.",
                e.name
            ));
            continue;
        }
        let what = match e.action.as_str() {
            EXTENSION_INSTALL => format!(
                "Plugin «{}»: se instala en cada nodo con {tool} install {}{} y un reinicio.",
                e.name,
                sh_quote(&e.name),
                e.version
                    .as_deref()
                    .map(|v| format!(" (versión {})", sh_quote(v)))
                    .unwrap_or_default()
            ),
            EXTENSION_UPDATE => format!(
                "Plugin «{}»: para pasarlo a la versión {} se quita ({tool} remove {}) y se instala esa versión en cada nodo, con un reinicio; la versión de un plugin sigue a la del servidor.",
                e.name,
                e.version.as_deref().unwrap_or("del origen"),
                sh_quote(&e.name)
            ),
            EXTENSION_REMOVE => format!(
                "Plugin «{}»: se quita en cada nodo con {tool} remove {} y un reinicio.",
                e.name,
                sh_quote(&e.name)
            ),
            other => format!(
                "Plugin «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            ),
        };
        out.warnings.push(what);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange};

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
    fn cluster_settings_script() {
        let s = script(
            Flavor::Elastic,
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "cluster.routing.allocation.disk.watermark.low",
                        Some("80%"),
                        Some(false),
                    ),
                    change(SCOPE_SERVER, "search.max_buckets", None, Some(false)),
                    change(
                        SCOPE_SERVER,
                        "thread_pool.write.size",
                        Some("4"),
                        Some(true),
                    ),
                    change(SCOPE_SERVER, "index.number_of_replicas", Some("2"), None),
                    change(SCOPE_SERVER, "xpack.ml.max_open_jobs", Some("10"), None),
                    change(SCOPE_DATABASE, "x", Some("1"), None),
                ],
                extensions: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "PUT /_cluster/settings\n{\n  \"persistent\": {\n    \"cluster.routing.allocation.disk.watermark.low\": \"80%\"\n  }\n}",
                "PUT /_cluster/settings\n{\n  \"persistent\": {\n    \"search.max_buckets\": null\n  }\n}",
                "PUT /_cluster/settings\n{\n  \"persistent\": {\n    \"xpack.ml.max_open_jobs\": \"10\"\n  }\n}",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(
            w.contains("elasticsearch.yml de cada nodo y con un reinicio: thread_pool.write.size.")
        );
        assert!(w.contains("«index.number_of_replicas» es de cada índice"));
        assert!(w.contains("no es dinámica"));
        assert!(w.contains("«x»: Elasticsearch no tiene configuración por base"));
        assert!(w.contains("transient"));
        // Each request parses as one console unit.
        for st in &s.statements {
            let units = crate::console::split(st);
            assert_eq!(units.len(), 1, "{st}");
        }
    }

    #[test]
    fn opensearch_plugins_are_warnings() {
        let ext = |name: &str, version: Option<&str>, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: "plugin".into(),
            version: version.map(str::to_string),
            action: action.into(),
        };
        let s = script(
            Flavor::OpenSearch,
            &SettingsChanges {
                database: None,
                settings: vec![change(
                    SCOPE_SERVER,
                    "plugins.security.ssl.http.enabled",
                    Some("true"),
                    None,
                )],
                extensions: vec![
                    ext("opensearch-knn", Some("2.17.1.0"), EXTENSION_INSTALL),
                    ext("opensearch-sql", None, EXTENSION_REMOVE),
                ],
            },
        )
        .unwrap();
        assert!(s.statements.is_empty());
        let w = s.warnings.join("\n");
        assert!(w.contains(
            "opensearch.yml de cada nodo y con un reinicio: plugins.security.ssl.http.enabled"
        ));
        assert!(w.contains("bin/opensearch-plugin install opensearch-knn (versión 2.17.1.0)"));
        assert!(w.contains("bin/opensearch-plugin remove opensearch-sql"));
    }

    #[test]
    fn plugin_commands_are_safe_to_paste() {
        let ext = |name: &str, version: Option<&str>, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: "plugin".into(),
            version: version.map(str::to_string),
            action: action.into(),
        };
        let s = script(
            Flavor::Elastic,
            &SettingsChanges {
                database: None,
                settings: vec![],
                extensions: vec![
                    ext("x; touch /tmp/p", None, EXTENSION_INSTALL),
                    ext("$(id)", None, EXTENSION_REMOVE),
                    ext("a`id`", Some("1"), EXTENSION_UPDATE),
                    ext(
                        "analysis-icu",
                        Some("x'; touch /tmp/p; echo '"),
                        EXTENSION_INSTALL,
                    ),
                    ext("repository-s3", Some("$(id)"), EXTENSION_INSTALL),
                ],
            },
        )
        .unwrap();
        let w = s.warnings.join("\n");
        assert!(
            w.contains("«x; touch /tmp/p» no es un nombre válido: quedó afuera."),
            "{w}"
        );
        assert!(
            w.contains("«$(id)» no es un nombre válido: quedó afuera."),
            "{w}"
        );
        assert!(
            w.contains("«a`id`» no es un nombre válido: quedó afuera."),
            "{w}"
        );
        assert!(
            !w.contains("install x;") && !w.contains("remove $(id)"),
            "{w}"
        );
        assert!(!w.contains("remove a`id`"), "{w}");
        assert!(
            w.contains(
                r"bin/elasticsearch-plugin install analysis-icu (versión 'x'\''; touch /tmp/p; echo '\''')"
            ),
            "{w}"
        );
        assert!(
            w.contains("bin/elasticsearch-plugin install repository-s3 (versión '$(id)')"),
            "{w}"
        );
    }

    #[test]
    fn reads_cluster_and_node_settings() {
        let cluster = J::parse(
            r#"{
              "persistent": {"cluster.routing.allocation.awareness.attributes": "zone,rack",
                             "search.max_buckets": "20000"},
              "transient": {"search.max_buckets": "30000"},
              "defaults": {
                "cluster.routing.allocation.awareness.attributes": [],
                "discovery.type": "single-node",
                "node.name": "n1",
                "network.host": ["0.0.0.0"],
                "indices.recovery.max_bytes_per_sec": "40mb",
                "action.destructive_requires_name": "true",
                "index.number_of_replicas": "1",
                "xpack.notification.email.account.x.smtp.password": "hunter2",
                "cluster.remote.a.proxy_address": "https://u:p@remote:9300",
                "ingest.geoip.downloader.endpoint": null,
                "thread_pool.write.size": "18"
              }
            }"#,
        )
        .unwrap();
        let nodes = J::parse(
            r#"{"nodes": {
                "a": {"settings": {"discovery.type": "single-node", "node.name": "n1", "path.home": "/usr/share/es"}},
                "b": {"settings": {"discovery.type": "single-node", "node.name": "n2", "path.home": "/usr/share/es"}}
            }}"#,
        )
        .unwrap();
        let got = settings_from(&cluster, Some(&nodes), "elasticsearch.yml");
        let find = |n: &str| {
            got.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        let aw = find("cluster.routing.allocation.awareness.attributes");
        assert_eq!(aw.value.as_deref(), Some("zone,rack"));
        assert_eq!(aw.kind.as_deref(), Some("list"));
        assert_eq!(aw.source.as_deref(), Some("persistent"));
        assert_eq!(aw.restart, Some(false));
        let mb = find("search.max_buckets");
        assert_eq!(mb.value.as_deref(), Some("30000"));
        assert_eq!(mb.source.as_deref(), Some("transient"));
        assert_eq!(mb.kind.as_deref(), Some("integer"));
        let dt = find("discovery.type");
        assert_eq!(dt.source.as_deref(), Some("elasticsearch.yml"));
        assert_eq!(dt.default, None);
        assert_eq!(dt.restart, Some(true));
        assert!(!dt.host_specific);
        // Different on each node, and a name of the node anyway.
        assert!(find("node.name").host_specific);
        assert!(find("path.home").host_specific);
        let rec = find("indices.recovery.max_bytes_per_sec");
        assert_eq!(rec.value.as_deref(), Some("40mb"));
        assert_eq!(rec.default.as_deref(), Some("40mb"));
        assert_eq!(rec.source.as_deref(), Some("default"));
        assert_eq!(
            find("action.destructive_requires_name").kind.as_deref(),
            Some("bool")
        );
        assert!(find("index.number_of_replicas").read_only);
        assert!(find("network.host").host_specific);
        let pw = find("xpack.notification.email.account.x.smtp.password");
        assert_eq!(pw.value, None);
        assert_eq!(pw.hash.as_deref().map(str::len), Some(64));
        assert!(find("cluster.remote.a.proxy_address").hash.is_some());
        assert_eq!(find("ingest.geoip.downloader.endpoint").value, None);
        assert_eq!(find("thread_pool.write.size").restart, Some(true));
    }

    #[test]
    fn plugins_once_per_name() {
        let cat = J::parse(
            r#"[{"name":"a","component":"analysis-icu","version":"8.15.3"},
                {"name":"b","component":"analysis-icu","version":"8.15.3"},
                {"name":"a","component":"repository-x","version":"1.0"},
                {"name":"b","component":"repository-x","version":"1.1"}]"#,
        )
        .unwrap();
        let p = plugins_from(&cat);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].name, "analysis-icu");
        assert_eq!(p[0].version.as_deref(), Some("8.15.3"));
        assert_eq!(p[1].version.as_deref(), Some("1.0, 1.1"));
        assert_eq!(p[1].kind, "plugin");
    }

    #[test]
    fn helpers() {
        assert_eq!(restart("cluster.routing.allocation.enable"), Some(false));
        assert_eq!(restart("http.tracer.include"), Some(false));
        assert_eq!(restart("http.max_content_length"), Some(true));
        assert_eq!(restart("cluster.name"), Some(true));
        assert_eq!(restart("cluster.name_x"), None);
        assert_eq!(restart("xpack.ml.max_open_jobs"), None);
        assert!(host_specific("http.port"));
        assert!(host_specific("xpack.security.http.ssl.key"));
        assert!(host_specific("xpack.security.http.ssl.keystore.path"));
        assert!(!host_specific("http.max_content_length"));
        assert!(secret("s3.client.default.access_key", None));
        assert!(secret("x", Some("http://user:pw@host")));
        assert!(!secret("x", Some("http://host:9200")));
        assert!(!secret("xpack.security.authc.token.enabled", Some("true")));
        assert_eq!(
            license_edition(&J::parse(r#"{"license":{"type":"platinum"}}"#).unwrap()).as_deref(),
            Some("Platinum")
        );
        assert_eq!(sh_quote("8.15.3"), "8.15.3");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("1.0, 1.1"), "'1.0, 1.1'");
        assert_eq!(sh_quote("$(id)"), "'$(id)'");
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
        assert!(plugin_name("analysis-icu") && plugin_name("opensearch-knn"));
        assert!(plugin_name("repository_s3.v2"));
        assert!(!plugin_name("-x") && !plugin_name("a b") && !plugin_name(""));
        assert!(!plugin_name("org.x:plugin:1.0") && !plugin_name("file:///p.zip"));
        assert_eq!(
            value_of(&J::parse("\"1.5\"").unwrap()).1.as_deref(),
            Some("real")
        );
        assert_eq!(value_of(&J::parse("\"30s\"").unwrap()).1, None);
    }
}
