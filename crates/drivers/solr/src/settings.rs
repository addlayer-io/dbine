//! "Comparar configuración" (docs/config-compare.md) on Solr, standalone
//! and SolrCloud:
//!
//! - **Version and edition:** `GET /solr/admin/info/system` (the Solr
//!   version, and the mode: SolrCloud or standalone).
//! - **Node:** the JVM's options (`jvm.jmx.commandLineArgs`: `-Xmx`,
//!   `-XX:…`), the Java version and the Solr system properties of
//!   `GET /solr/admin/info/properties` (what `solr.in.sh` / `SOLR_OPTS`
//!   gave the node): only a restart changes them.
//! - **Cluster (SolrCloud):** the cluster properties of `clusterprops.json`
//!   (`CLUSTERSTATUS`), nested ones with dots (`defaults.collection.numShards`).
//! - **Each collection (core, in standalone):** its configuration as
//!   `GET /solr/<c>/config` gives it (`updateHandler`, `query` and its
//!   caches, `requestDispatcher`, `indexConfig`, `jmx`, the directory and
//!   codec factories, `luceneMatchVersion`), named `<c>/<property>` and
//!   grouped by collection; what `configoverlay.json` sets
//!   (`GET /solr/<c>/config/overlay`) has that as its source, the rest comes
//!   from `solrconfig.xml`. The overlay's user properties are
//!   `<c>/userProps.<name>`.
//! - **Extensions:** the modules the node loads (`solr.modules`), and in
//!   SolrCloud the packages (`/api/cluster/package`) and cluster plugins
//!   (`/api/cluster/plugin`).
//! - **Database:** Solr has no level between the server and its
//!   collections (its only "database" is `default`).
//! - **Script:** the Config API (`set-property` / `unset-property`,
//!   `set-user-property` / `unset-user-property`) per collection, which
//!   reloads it; `CLUSTERPROP` for cluster properties, `PUT
//!   /api/cluster/properties` for nested ones; removing a cluster plugin.
//!   The rest (node options, `solrconfig.xml`-only properties, modules,
//!   packages) are warnings that name where they change.
//!
//! Values that can hold a password, a key or a token are sealed.

use crate::SolrSession;
use dbine_driver::settings::{
    Extension, ServerSettings, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// The properties the Config API's `set-property` takes (the rest of a
/// collection's configuration changes only in its `solrconfig.xml`).
const EDITABLE: &[&str] = &[
    "updateHandler.autoCommit.maxDocs",
    "updateHandler.autoCommit.maxTime",
    "updateHandler.autoCommit.openSearcher",
    "updateHandler.autoSoftCommit.maxDocs",
    "updateHandler.autoSoftCommit.maxTime",
    "updateHandler.commitWithin.softCommit",
    "updateHandler.indexWriter.closeWaitsForMerges",
    "query.filterCache.class",
    "query.filterCache.size",
    "query.filterCache.initialSize",
    "query.filterCache.autowarmCount",
    "query.filterCache.maxRamMB",
    "query.filterCache.regenerator",
    "query.queryResultCache.class",
    "query.queryResultCache.size",
    "query.queryResultCache.initialSize",
    "query.queryResultCache.autowarmCount",
    "query.queryResultCache.maxRamMB",
    "query.queryResultCache.regenerator",
    "query.documentCache.class",
    "query.documentCache.size",
    "query.documentCache.initialSize",
    "query.documentCache.regenerator",
    "query.fieldValueCache.class",
    "query.fieldValueCache.size",
    "query.fieldValueCache.initialSize",
    "query.fieldValueCache.autowarmCount",
    "query.fieldValueCache.regenerator",
    "jmx.agentId",
    "jmx.serviceUrl",
    "jmx.rootName",
    "requestDispatcher.handleSelect",
    "requestDispatcher.requestParsers.multipartUploadLimitInKB",
    "requestDispatcher.requestParsers.formdataUploadLimitInKB",
    "requestDispatcher.requestParsers.enableRemoteStreaming",
    "requestDispatcher.requestParsers.enableStreamBody",
    "requestDispatcher.requestParsers.addHttpRequestToContext",
    "query.useFilterForSortedQuery",
    "query.queryResultWindowSize",
    "query.queryResultMaxDocsCached",
    "query.enableLazyFieldLoading",
    "query.boolTofilterOptimizer",
    "query.maxBooleanClauses",
];

/// The sections of `GET /solr/<c>/config` that are settings (the rest are
/// handler and component definitions).
const SECTIONS: &[&str] = &[
    "luceneMatchVersion",
    "updateHandler",
    "query",
    "requestDispatcher",
    "indexConfig",
    "jmx",
    "directoryFactory",
    "codecFactory",
];

/// `GET /config` names two request parser limits other than the Config API.
fn editable_name(name: &str) -> &str {
    match name {
        "requestDispatcher.requestParsers.multipartUploadLimitKB" => {
            "requestDispatcher.requestParsers.multipartUploadLimitInKB"
        }
        "requestDispatcher.requestParsers.formUploadLimitKB" => {
            "requestDispatcher.requestParsers.formdataUploadLimitInKB"
        }
        other => other,
    }
}

/// Top-level cluster properties `CLUSTERPROP` takes; `ext.*` are custom.
const CLUSTER_PROPS: &[&str] = &[
    "urlScheme",
    "autoAddReplicas",
    "location",
    "maxCoresPerNode",
    "legacyCloud",
    "defaultShardPreferences",
    "samplePercentage",
];

/// Nested cluster properties (an object under the first segment).
fn nested_cluster_prop(name: &str) -> bool {
    name.starts_with("defaults.") || name.starts_with("collectionDefaults.")
}

fn cluster_prop(name: &str) -> bool {
    CLUSTER_PROPS.contains(&name) || name.starts_with("ext.") || nested_cluster_prop(name)
}

/// JVM and OS system properties that say nothing about Solr's configuration.
fn jvm_noise(name: &str) -> bool {
    const NOISE: &[&str] = &[
        "java.", "javax.", "sun.", "jdk.", "os.", "user.", "file.", "line.", "path.", "native.",
        "stdout.", "stderr.", "jna.", "awt.", "com.sun.",
    ];
    (NOISE.iter().any(|p| name.starts_with(p)) && name != "java.version")
        || matches!(
            name,
            "socksNonProxyHosts"
                | "ftp.nonProxyHosts"
                | "http.nonProxyHosts"
                | "jetty.git.hash"
                | "jetty.build"
                | "jetty.tag.version"
        )
}

/// Paths, hosts, ports and addresses of this node.
pub(crate) fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "host",
        "port",
        "dir",
        "home",
        "path",
        "file",
        "base",
        "install",
        "script",
        "zkrun",
        "-xlog",
        "serviceurl",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// A value that may hold a password, a key, a token or credentials in a URL.
pub(crate) fn secret(name: &str, value: Option<&str>) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "passphrase",
        "secret",
        "credential",
        "token",
        "apikey",
    ]
    .iter()
    .any(|w| n.contains(w))
        || n.ends_with(".key")
        || n.ends_with("_key")
        || value.is_some_and(|v| {
            v.split_once("://").is_some_and(|(_, rest)| {
                let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
                authority
                    .rsplit_once('@')
                    .is_some_and(|(info, _)| info.contains(':'))
            })
        })
}

/// A JSON value as text and the kind it shows.
fn value_of(v: &J) -> (Option<String>, Option<String>) {
    match v {
        J::Null => (None, None),
        J::Bool(b) => (Some(b.to_string()), Some("bool".into())),
        J::Num(n) => (
            Some(n.to_string()),
            Some(if n.is_f64() { "real" } else { "integer" }.into()),
        ),
        J::Arr(items) => (
            Some(items.iter().map(J::text).collect::<Vec<_>>().join(",")),
            Some("list".into()),
        ),
        other => {
            let t = other.text();
            let kind = if t == "true" || t == "false" {
                Some("bool".to_string())
            } else if t.parse::<i64>().is_ok() {
                Some("integer".to_string())
            } else {
                None
            };
            (Some(t), kind)
        }
    }
}

/// Every scalar under `v`, with its dotted path from `prefix`.
fn flatten(prefix: &str, v: &J, out: &mut Vec<(String, J)>) {
    match v {
        J::Obj(o) => {
            for (k, x) in o {
                let p = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&p, x, out);
            }
        }
        other => out.push((prefix.to_string(), other.clone())),
    }
}

fn seal_if_secret(mut s: Setting) -> Setting {
    let last = s
        .name
        .rsplit(['/', '.'])
        .next()
        .unwrap_or(&s.name)
        .to_string();
    if secret(&s.name, s.value.as_deref()) || secret(&last, None) {
        s.seal();
    }
    s
}

/// The node's JVM options, Java version and Solr system properties.
pub(crate) fn node_settings(info: &J, props: Option<&J>) -> Vec<Setting> {
    let mut out = Vec::new();
    let args = info
        .at(&["jvm", "jmx", "commandLineArgs"])
        .and_then(J::as_arr)
        .unwrap_or(&[]);
    for a in args.iter().filter_map(J::as_str) {
        let (name, value, kind) = if let Some(flag) = a.strip_prefix("-XX:+") {
            (format!("-XX:{flag}"), "true".to_string(), Some("bool"))
        } else if let Some(flag) = a.strip_prefix("-XX:-") {
            (format!("-XX:{flag}"), "false".to_string(), Some("bool"))
        } else if let Some(kv) = a.strip_prefix("-XX:") {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            let kind = v.parse::<i64>().is_ok().then_some("integer");
            (format!("-XX:{k}"), v.to_string(), kind)
        } else if let Some(rest) = a.strip_prefix("-Xlog:") {
            ("-Xlog".to_string(), rest.to_string(), None)
        } else if let Some(n) = ["-Xms", "-Xmx", "-Xss", "-Xmn"]
            .iter()
            .find(|p| a.starts_with(**p))
        {
            (n.to_string(), a[n.len()..].to_string(), None)
        } else {
            // `-D…` are the system properties below.
            continue;
        };
        out.push(Setting {
            category: Some("jvm".into()),
            kind: kind.map(str::to_string),
            source: Some("SOLR_OPTS".into()),
            restart: Some(true),
            host_specific: host_specific(&name),
            ..Setting::server(name, Some(value))
        });
    }
    let mut seen = std::collections::HashSet::new();
    for (k, v) in props
        .and_then(|p| p.get("system.properties"))
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        if jvm_noise(k) || !seen.insert(k.clone()) {
            continue;
        }
        let (value, kind) = value_of(v);
        let built_in = k == "java.version" || k == "jetty.version";
        out.push(seal_if_secret(Setting {
            category: Some("system".into()),
            kind,
            source: Some(if built_in { "JVM" } else { "SOLR_OPTS" }.into()),
            restart: (!built_in).then_some(true),
            read_only: built_in,
            host_specific: host_specific(k),
            ..Setting::server(k.clone(), value)
        }));
    }
    if let Some(zk) = info.get("zkHost").and_then(J::as_str) {
        if !seen.contains("zkHost") {
            out.push(Setting {
                category: Some("system".into()),
                source: Some("SOLR_OPTS".into()),
                restart: Some(true),
                host_specific: true,
                ..Setting::server("zkHost", Some(zk.to_string()))
            });
        }
    }
    for (k, v) in info
        .get("security")
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let (value, kind) = value_of(v);
        let tls = k == "tls";
        out.push(Setting {
            category: Some("security".into()),
            kind,
            source: Some(
                if tls {
                    "SOLR_SSL_ENABLED"
                } else {
                    "security.json"
                }
                .into(),
            ),
            restart: tls.then_some(true),
            ..Setting::server(format!("security.{k}"), value)
        });
    }
    out
}

/// The cluster properties of `CLUSTERSTATUS` (`cluster.properties`).
pub(crate) fn cluster_settings(status: &J) -> Vec<Setting> {
    let mut flat = Vec::new();
    if let Some(p) = status.at(&["cluster", "properties"]) {
        flatten("", p, &mut flat);
    }
    flat.into_iter()
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| {
            let (value, kind) = value_of(&v);
            seal_if_secret(Setting {
                category: Some("cluster".into()),
                kind,
                source: Some("clusterprops.json".into()),
                restart: Some(false),
                ..Setting::server(k, value)
            })
        })
        .collect()
}

/// A collection's (or core's) configuration: `GET /solr/<c>/config` and
/// its overlay.
pub(crate) fn collection_settings(coll: &str, config: &J, overlay: Option<&J>) -> Vec<Setting> {
    let mut flat = Vec::new();
    if let Some(cfg) = config.get("config") {
        for section in SECTIONS {
            if let Some(v) = cfg.get(section) {
                flatten(section, v, &mut flat);
            }
        }
    }
    let mut overlaid = Vec::new();
    if let Some(props) = overlay.and_then(|o| o.at(&["overlay", "props"])) {
        flatten("", props, &mut overlaid);
    }
    let mut all: BTreeMap<String, (J, bool)> = BTreeMap::new();
    for (k, v) in flat {
        // A cache's `name` is the section's own.
        if k.ends_with(".name") && k.starts_with("query.") {
            continue;
        }
        all.insert(editable_name(&k).to_string(), (v, false));
    }
    for (k, v) in overlaid {
        all.insert(k, (v, true));
    }
    let mut out: Vec<Setting> = all
        .into_iter()
        .map(|(k, (v, from_overlay))| {
            let (value, kind) = value_of(&v);
            let editable = EDITABLE.contains(&k.as_str());
            seal_if_secret(Setting {
                category: Some(coll.to_string()),
                kind,
                source: Some(
                    if from_overlay {
                        "configoverlay.json"
                    } else {
                        "solrconfig.xml"
                    }
                    .into(),
                ),
                // The Config API reloads the collection.
                restart: editable.then_some(false),
                // Data directories and the JMX address are this host's.
                host_specific: k.ends_with("Dir") || k.ends_with(".dir") || k == "jmx.serviceUrl",
                ..Setting::server(format!("{coll}/{k}"), value)
            })
        })
        .collect();
    for (k, v) in overlay
        .and_then(|o| o.at(&["overlay", "userProps"]))
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let (value, kind) = value_of(v);
        out.push(seal_if_secret(Setting {
            category: Some(coll.to_string()),
            kind,
            source: Some("configoverlay.json".into()),
            restart: Some(false),
            ..Setting::server(format!("{coll}/userProps.{k}"), value)
        }));
    }
    out
}

/// Modules (`solr.modules`), packages and cluster plugins.
pub(crate) fn extensions_from(
    modules: Option<&str>,
    version: &str,
    packages: Option<&J>,
    plugins: Option<&J>,
) -> Vec<Extension> {
    let mut out: Vec<Extension> = modules
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| Extension {
            scope: SCOPE_SERVER.into(),
            name: m.to_string(),
            // Modules ship with Solr.
            version: (!version.is_empty()).then(|| version.to_string()),
            kind: "module".into(),
            status: None,
        })
        .collect();
    for (name, versions) in packages
        .and_then(|p| p.at(&["result", "packages"]))
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let mut vs: Vec<String> = versions
            .as_arr()
            .unwrap_or(&[])
            .iter()
            .filter_map(|v| v.get("version").map(J::text))
            .collect();
        vs.sort();
        out.push(Extension {
            scope: SCOPE_SERVER.into(),
            name: name.clone(),
            version: (!vs.is_empty()).then(|| vs.join(", ")),
            kind: "package".into(),
            status: None,
        });
    }
    for (name, p) in plugins
        .and_then(|p| p.get("plugin"))
        .and_then(J::as_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        out.push(Extension {
            scope: SCOPE_SERVER.into(),
            name: name.clone(),
            version: p.get("version").map(J::text).filter(|v| !v.is_empty()),
            kind: "plugin".into(),
            status: p.get("class").map(J::text),
        });
    }
    out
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

pub(crate) async fn read(s: &SolrSession, _database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let info = s.get_json("/solr/admin/info/system?wt=json").await?;
    out.version = info
        .at(&["lucene", "solr-spec-version"])
        .map(J::text)
        .unwrap_or_default();
    out.edition = Some(if s.cloud { "SolrCloud" } else { "Standalone" }.into());
    let props = noted(
        s.get_json("/solr/admin/info/properties?wt=json").await,
        "las propiedades del sistema",
        &mut out.notes,
    )?;
    out.settings = node_settings(&info, props.as_ref());
    let mut collections: Vec<String> = Vec::new();
    if s.cloud {
        if let Some(status) = noted(
            s.get_json("/solr/admin/collections?action=CLUSTERSTATUS&wt=json")
                .await,
            "las propiedades del clúster",
            &mut out.notes,
        )? {
            out.settings.extend(cluster_settings(&status));
            collections = status
                .at(&["cluster", "collections"])
                .and_then(J::as_obj)
                .map(|o| o.iter().map(|(k, _)| k.clone()).collect())
                .unwrap_or_default();
        }
    } else if let Some(cores) = noted(
        s.get_json("/solr/admin/cores?action=STATUS&indexInfo=false&wt=json")
            .await,
        "los cores",
        &mut out.notes,
    )? {
        collections = cores
            .get("status")
            .and_then(J::as_obj)
            .map(|o| o.iter().map(|(k, _)| k.clone()).collect())
            .unwrap_or_default();
    }
    collections.retain(|c| !c.starts_with('.'));
    collections.sort();
    let seg = crate::transfer::seg;
    for c in &collections {
        let what = format!("la configuración de «{c}»");
        let Some(config) = noted(
            s.get_json(&format!("/solr/{}/config?wt=json", seg(c)))
                .await,
            &what,
            &mut out.notes,
        )?
        else {
            continue;
        };
        let overlay = noted(
            s.get_json(&format!("/solr/{}/config/overlay?wt=json", seg(c)))
                .await,
            &what,
            &mut out.notes,
        )?;
        out.settings
            .extend(collection_settings(c, &config, overlay.as_ref()));
    }
    let modules = props
        .as_ref()
        .and_then(|p| p.at(&["system.properties", "solr.modules"]))
        .map(J::text);
    let (packages, plugins) = if s.cloud {
        (
            noted(
                s.get_json("/api/cluster/package").await,
                "los paquetes",
                &mut out.notes,
            )?,
            noted(
                s.get_json("/api/cluster/plugin").await,
                "los plugins del clúster",
                &mut out.notes,
            )?,
        )
    } else {
        (None, None)
    };
    out.extensions = extensions_from(
        modules.as_deref(),
        &out.version,
        packages.as_ref(),
        plugins.as_ref(),
    );
    Ok(out)
}

/// A query-string value or path segment.
fn enc(v: &str) -> String {
    crate::transfer::seg(v)
}

/// The value as JSON: what Solr's APIs store (the Config API converts
/// strings to the property's type).
fn json_value(v: Option<&str>) -> J {
    match v {
        Some(v) => J::Str(v.to_string()),
        None => J::Null,
    }
}

/// `{"a": {"b": {"c": v}}}` for `a.b.c`.
fn nested(path: &str, v: J) -> J {
    path.rsplit('.')
        .fold(v, |inner, k| J::Obj(vec![(k.to_string(), inner)]))
}

/// The statements that give the server `changes`, in the console's syntax.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut node = Vec::new();
    let mut file_only: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Per collection: set-property, unset-property, set-user-property,
    // unset-user-property.
    type Commands = (Vec<(String, J)>, Vec<J>, Vec<(String, J)>, Vec<J>);
    let mut per_coll: BTreeMap<String, Commands> = BTreeMap::new();
    let mut nested_used = false;
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            let why = if c.scope == SCOPE_DATABASE {
                "Solr no tiene configuración por base".to_string()
            } else {
                format!("alcance «{}» desconocido", c.scope)
            };
            out.warnings.push(format!("«{name}»: {why}: quedó afuera."));
            continue;
        }
        if let Some((coll, prop)) = name.split_once('/') {
            let cmds = per_coll.entry(coll.to_string()).or_default();
            if let Some(user) = prop.strip_prefix("userProps.") {
                match &c.value {
                    Some(_) => cmds
                        .2
                        .push((user.to_string(), json_value(c.value.as_deref()))),
                    None => cmds.3.push(J::Str(user.to_string())),
                }
            } else if EDITABLE.contains(&prop) {
                match &c.value {
                    Some(_) => cmds
                        .0
                        .push((prop.to_string(), json_value(c.value.as_deref()))),
                    None => cmds.1.push(J::Str(prop.to_string())),
                }
            } else {
                file_only
                    .entry(coll.to_string())
                    .or_default()
                    .push(prop.to_string());
            }
            continue;
        }
        if c.restart == Some(true) || !cluster_prop(name) {
            node.push(name.to_string());
            continue;
        }
        if nested_cluster_prop(name) {
            nested_used = true;
            let body = nested(name, json_value(c.value.as_deref()));
            out.statements
                .push(format!("PUT /api/cluster/properties\n{}", body.pretty()));
        } else {
            let val = c
                .value
                .as_deref()
                .map(|v| format!("&val={}", enc(v)))
                .unwrap_or_default();
            out.statements.push(format!(
                "GET /solr/admin/collections?action=CLUSTERPROP&name={}{val}",
                enc(name)
            ));
        }
    }
    for (coll, (set, unset, set_user, unset_user)) in per_coll {
        let mut body = Vec::new();
        if !set.is_empty() {
            body.push(("set-property".to_string(), J::Obj(set)));
        }
        if !unset.is_empty() {
            body.push(("unset-property".to_string(), J::Arr(unset)));
        }
        if !set_user.is_empty() {
            body.push(("set-user-property".to_string(), J::Obj(set_user)));
        }
        if !unset_user.is_empty() {
            body.push(("unset-user-property".to_string(), J::Arr(unset_user)));
        }
        if body.is_empty() {
            continue;
        }
        out.statements.push(format!(
            "POST /solr/{}/config\n{}",
            enc(&coll),
            J::Obj(body).pretty()
        ));
    }
    if out.statements.iter().any(|s| s.starts_with("POST /solr/")) {
        out.warnings.push(
            "La Config API escribe configoverlay.json, que gana sobre solrconfig.xml, y recarga la colección; \
             en SolrCloud el overlay es del configset: alcanza a todas las colecciones que lo usan. \
             Quitar una propiedad del overlay devuelve el valor de solrconfig.xml."
                .into(),
        );
    }
    for (coll, props) in file_only {
        out.warnings.push(format!(
            "«{coll}»: solo se cambian en su solrconfig.xml (en SolrCloud, el del configset en ZooKeeper) y recargando la colección: {}. Quedaron afuera.",
            props.join(", ")
        ));
    }
    if !node.is_empty() {
        out.warnings.push(format!(
            "Solo se cambian en solr.in.sh (SOLR_HEAP, SOLR_OPTS, SOLR_MODULES…) de cada nodo y con un reinicio: {}. Quedaron afuera.",
            node.join(", ")
        ));
    }
    if nested_used {
        out.warnings.push(
            "Las propiedades de clúster anidadas usan la API v2 de Solr 9 (PUT /api/cluster/properties); \
             en Solr 8 se cambian con POST /api/cluster y set-obj-property."
                .into(),
        );
    }
    for e in &changes.extensions {
        let version = e
            .version
            .as_deref()
            .map(|v| format!(" (versión {v})"))
            .unwrap_or_default();
        match (e.kind.as_str(), e.action.as_str()) {
            ("plugin", EXTENSION_REMOVE) => out.statements.push(format!(
                "POST /api/cluster/plugin\n{}",
                J::Obj(vec![("remove".into(), J::Str(e.name.clone()))]).pretty()
            )),
            ("plugin", EXTENSION_INSTALL | EXTENSION_UPDATE) => out.warnings.push(format!(
                "Plugin de clúster «{}»{version}: se agrega o actualiza con POST /api/cluster/plugin (add / update), con su clase y su paquete: quedó afuera.",
                e.name
            )),
            ("package", EXTENSION_INSTALL | EXTENSION_UPDATE) => out.warnings.push(format!(
                "Paquete «{}»{version}: se instala con bin/solr package install {}{} (y deploy en las colecciones que lo usen): quedó afuera.",
                e.name,
                e.name,
                e.version.as_deref().map(|v| format!(":{v}")).unwrap_or_default()
            )),
            ("package", EXTENSION_REMOVE) => out.warnings.push(format!(
                "Paquete «{}»: se quita con bin/solr package undeploy y remove: quedó afuera.",
                e.name
            )),
            (_, EXTENSION_INSTALL | EXTENSION_UPDATE | EXTENSION_REMOVE) => out.warnings.push(format!(
                "Módulo «{}»: se activa o desactiva en SOLR_MODULES de solr.in.sh (o en solr.xml) de cada nodo, con un reinicio; su versión es la de Solr: quedó afuera.",
                e.name
            )),
            (_, other) => out.warnings.push(format!(
                "«{}»: acción «{other}» desconocida: quedó afuera.",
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

    fn change(name: &str, value: Option<&str>, restart: Option<bool>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    #[test]
    fn settings_script() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change(
                    "films/updateHandler.autoCommit.maxTime",
                    Some("20000"),
                    Some(false),
                ),
                change("films/query.filterCache.size", None, Some(false)),
                change("films/userProps.my.prop", Some("x"), Some(false)),
                change("films/indexConfig.ramBufferSizeMB", Some("200"), None),
                change("urlScheme", Some("https"), Some(false)),
                change("ext.team", None, Some(false)),
                change("defaults.collection.numShards", Some("2"), Some(false)),
                change("-Xmx", Some("2g"), Some(true)),
                change("solr.jetty.request.header.size", Some("65535"), Some(true)),
                SettingChange {
                    scope: SCOPE_DATABASE.into(),
                    ..change("x", None, None)
                },
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "GET /solr/admin/collections?action=CLUSTERPROP&name=urlScheme&val=https",
                "GET /solr/admin/collections?action=CLUSTERPROP&name=ext.team",
                "PUT /api/cluster/properties\n{\n  \"defaults\": {\n    \"collection\": {\n      \"numShards\": \"2\"\n    }\n  }\n}",
                "POST /solr/films/config\n{\n  \"set-property\": {\n    \"updateHandler.autoCommit.maxTime\": \"20000\"\n  },\n  \"unset-property\": [\n    \"query.filterCache.size\"\n  ],\n  \"set-user-property\": {\n    \"my.prop\": \"x\"\n  }\n}",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("«films»: solo se cambian en su solrconfig.xml"));
        assert!(w.contains("indexConfig.ramBufferSizeMB"));
        assert!(w.contains("con un reinicio: -Xmx, solr.jetty.request.header.size."));
        assert!(w.contains("«x»: Solr no tiene configuración por base"));
        assert!(w.contains("configoverlay.json"));
        for st in &s.statements {
            assert_eq!(
                dbine_driver_elasticsearch::console::split(st).len(),
                1,
                "{st}"
            );
        }
    }

    #[test]
    fn extensions_script() {
        let ext = |name: &str, kind: &str, action: &str| ExtensionChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            kind: kind.into(),
            version: Some("1.0".into()),
            action: action.into(),
        };
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![],
            extensions: vec![
                ext("my-plugin", "plugin", EXTENSION_REMOVE),
                ext("sql", "module", EXTENSION_INSTALL),
                ext("mypkg", "package", EXTENSION_INSTALL),
            ],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["POST /api/cluster/plugin\n{\n  \"remove\": \"my-plugin\"\n}"]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("SOLR_MODULES"));
        assert!(w.contains("bin/solr package install mypkg:1.0"));
    }

    #[test]
    fn reads_node_cluster_and_collection_settings() {
        let info = J::parse(
            r#"{"zkHost": "zk:2181", "security": {"tls": false, "authenticationPlugin": "BasicAuthPlugin"},
                "jvm": {"jmx": {"commandLineArgs": ["-Xms512m", "-Xmx512m", "-XX:+UseG1GC",
                  "-XX:-UseLargePages", "-XX:MaxGCPauseMillis=250", "-Xlog:gc*:file=/var/solr/logs/gc.log",
                  "-Dsolr.solr.home=/var/solr/data"]}}}"#,
        )
        .unwrap();
        let props = J::parse(
            r#"{"system.properties": {"java.version": "17.0.2", "java.home": "/opt/java",
                "solr.solr.home": "/var/solr/data", "STOP.KEY": "solrrocks", "solr.modules": "sql",
                "zkClientTimeout": "30000", "jetty.git.hash": "abc"}}"#,
        )
        .unwrap();
        let got = node_settings(&info, Some(&props));
        let find = |n: &str| {
            got.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        assert_eq!(find("-Xmx").value.as_deref(), Some("512m"));
        assert_eq!(find("-Xmx").restart, Some(true));
        assert_eq!(find("-XX:UseG1GC").value.as_deref(), Some("true"));
        assert_eq!(find("-XX:UseLargePages").kind.as_deref(), Some("bool"));
        assert_eq!(find("-XX:MaxGCPauseMillis").value.as_deref(), Some("250"));
        assert!(find("-Xlog").host_specific);
        assert!(find("java.version").read_only);
        assert!(!got
            .iter()
            .any(|s| s.name == "java.home" || s.name == "jetty.git.hash"));
        assert!(find("solr.solr.home").host_specific);
        assert!(find("STOP.KEY").hash.is_some());
        assert_eq!(find("zkClientTimeout").kind.as_deref(), Some("integer"));
        assert!(find("zkHost").host_specific);
        assert_eq!(
            find("security.authenticationPlugin").source.as_deref(),
            Some("security.json")
        );

        let status = J::parse(
            r#"{"cluster": {"properties": {"urlScheme": "https", "defaults": {"collection": {"numShards": 2}}}}}"#,
        )
        .unwrap();
        let cl = cluster_settings(&status);
        assert_eq!(cl.len(), 2);
        assert_eq!(cl[1].name, "defaults.collection.numShards");
        assert_eq!(cl[1].kind.as_deref(), Some("integer"));
        assert_eq!(cl[0].source.as_deref(), Some("clusterprops.json"));

        let config = J::parse(
            r#"{"config": {"luceneMatchVersion": "9.12", "updateHandler": {"autoCommit": {"maxTime": 15000, "openSearcher": false}},
                "query": {"filterCache": {"name": "filterCache", "size": "512"}},
                "requestDispatcher": {"requestParsers": {"multipartUploadLimitKB": 2048}},
                "indexConfig": {"ramBufferSizeMB": 100.0}, "requestHandler": {"/select": {}}}}"#,
        )
        .unwrap();
        let overlay = J::parse(
            r#"{"overlay": {"props": {"updateHandler": {"autoCommit": {"maxTime": 20000}}}, "userProps": {"a.password": "x"}}}"#,
        )
        .unwrap();
        let co = collection_settings("films", &config, Some(&overlay));
        let find = |n: &str| {
            co.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n}"))
        };
        let mt = find("films/updateHandler.autoCommit.maxTime");
        assert_eq!(mt.value.as_deref(), Some("20000"));
        assert_eq!(mt.source.as_deref(), Some("configoverlay.json"));
        assert_eq!(mt.restart, Some(false));
        assert_eq!(mt.category.as_deref(), Some("films"));
        let os = find("films/updateHandler.autoCommit.openSearcher");
        assert_eq!(os.source.as_deref(), Some("solrconfig.xml"));
        assert_eq!(os.kind.as_deref(), Some("bool"));
        assert_eq!(
            find("films/query.filterCache.size").kind.as_deref(),
            Some("integer")
        );
        assert!(!co.iter().any(|s| s.name.ends_with("filterCache.name")));
        assert!(co
            .iter()
            .any(|s| s.name == "films/requestDispatcher.requestParsers.multipartUploadLimitInKB"));
        let rb = find("films/indexConfig.ramBufferSizeMB");
        assert_eq!(rb.kind.as_deref(), Some("real"));
        assert_eq!(rb.restart, None);
        assert!(!co.iter().any(|s| s.name.contains("requestHandler")));
        assert!(find("films/userProps.a.password").hash.is_some());
    }

    #[test]
    fn extensions() {
        let packages = J::parse(
            r#"{"result": {"packages": {"mypkg": [{"version": "1.0"}, {"version": "1.1"}]}}}"#,
        )
        .unwrap();
        let plugins =
            J::parse(r#"{"plugin": {"p1": {"class": "mypkg:x.Y", "version": "1.1"}}}"#).unwrap();
        let e = extensions_from(Some("sql, ltr"), "9.10.1", Some(&packages), Some(&plugins));
        assert_eq!(e.len(), 4);
        assert_eq!((e[0].name.as_str(), e[0].kind.as_str()), ("sql", "module"));
        assert_eq!(e[0].version.as_deref(), Some("9.10.1"));
        assert_eq!(e[2].version.as_deref(), Some("1.0, 1.1"));
        assert_eq!((e[3].name.as_str(), e[3].kind.as_str()), ("p1", "plugin"));
    }
}
