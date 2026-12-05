//! "Comparar configuración" (docs/config-compare.md) on Qdrant: what its
//! API reports of the server's configuration, and the one part it changes
//! at runtime. Qdrant has no databases, so every setting is the server's;
//! the collections' own settings are compared with "Comparar esquemas".
//!
//! - **Version:** `GET /` (`version`; the build's `commit` as a setting).
//! - **Settings:** `GET /telemetry?details_level=2`, named as the
//!   configuration file names them: the compiled-in features
//!   (`features.<x>`, read-only), the feature flags (`feature_flags.<x>`),
//!   `storage.low_memory_mode`, `storage.hnsw_global_config.*`, the
//!   cluster's (`cluster.enabled`, `cluster.<x>`), the search pool Qdrant
//!   sized (`search_pool.*`, reported) and the host (`system.*`,
//!   host-specific); and the resource quotas (`GET /quotas`, Qdrant 1.18
//!   on) as `quotas.<x>`.
//! - **Script:** the quotas, with `PUT /quotas`; everything else comes from
//!   `config/config.yaml` or a `QDRANT__…` environment variable and needs a
//!   restart, so a warning names each one with its variable.

use crate::QdrantSession;
use dbine_driver::settings::{ServerSettings, Setting, SettingsChanges, SCOPE_SERVER};
use dbine_driver::{Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::J;

/// The quotas `PUT /quotas` takes; it replaces all of them.
const QUOTAS: &[&str] = &[
    "enabled",
    "max_resident_memory_percent",
    "max_disk_usage_percent",
    "release_margin_percent",
];

/// Where a setting's value comes from, which says what can change it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Origin {
    /// Compiled into the binary.
    Compiled,
    /// The configuration file or a `QDRANT__…` variable, read at start.
    File,
    /// `PUT /quotas`, at once.
    Quota,
    /// What Qdrant works out or reports about itself.
    Reported,
    /// The machine it runs on.
    Host,
}

/// A JSON value's text and kind (`None`: null).
fn scalar(v: &J) -> (Option<String>, Option<String>) {
    match v {
        J::Null => (None, None),
        J::Bool(b) => (Some(b.to_string()), Some("bool".into())),
        J::Num(n) => (
            Some(n.to_string()),
            Some(if n.is_f64() { "real" } else { "integer" }.into()),
        ),
        J::Str(s) => (Some(s.clone()), Some("string".into())),
        J::Arr(items) => (
            Some(items.iter().map(J::text).collect::<Vec<_>>().join(",")),
            Some("list".into()),
        ),
        J::Obj(_) => (Some(v.compact()), None),
    }
}

/// Every leaf of `j`, named `prefix.key.key…`.
fn leaves(prefix: &str, j: &J, out: &mut Vec<(String, J)>) {
    match j {
        J::Obj(o) => {
            for (k, v) in o {
                leaves(&format!("{prefix}.{k}"), v, out);
            }
        }
        _ => out.push((prefix.to_string(), j.clone())),
    }
}

/// The unit Qdrant's names carry.
fn unit(name: &str) -> Option<String> {
    let u = if name.ends_with("_percent") {
        "%"
    } else if name.ends_with("_ms") {
        "ms"
    } else if name.ends_with("_sec") || name.ends_with("_secs") {
        "s"
    } else if name.ends_with("_kb") || name == "system.ram_size" || name == "system.disk_size" {
        "kB"
    } else if name.ends_with("_mb") {
        "MB"
    } else {
        return None;
    };
    Some(u.into())
}

/// Settings that may hold a key or a password.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["api_key", "password", "secret", "token"]
        .iter()
        .any(|s| n.contains(s))
}

fn setting(name: String, v: &J, origin: Origin) -> Setting {
    let (value, kind) = scalar(v);
    let mut s = Setting {
        scope: SCOPE_SERVER.into(),
        category: name.split('.').next().map(str::to_string),
        unit: unit(&name),
        value,
        kind,
        restart: match origin {
            Origin::File => Some(true),
            Origin::Quota => Some(false),
            _ => None,
        },
        read_only: matches!(origin, Origin::Compiled | Origin::Reported | Origin::Host),
        host_specific: origin == Origin::Host,
        name,
        ..Default::default()
    };
    if secret(&s.name) {
        s.seal();
    }
    s
}

/// The settings of `GET /`'s answer, the telemetry's `result` and the
/// quotas' `config` (`GET /quotas`, or the telemetry's own).
pub fn read_reports(root: &J, telemetry: Option<&J>, quotas: Option<&J>) -> Vec<Setting> {
    let mut out = Vec::new();
    if let Some(commit) = root.get("commit").filter(|c| !matches!(c, J::Null)) {
        out.push(setting("commit".into(), commit, Origin::Reported));
    }
    let t = |path: &[&str]| telemetry.and_then(|t| t.at(path));
    let mut put = |prefix: &str, j: Option<&J>, origin: Origin| {
        let Some(j) = j else { return };
        let mut found = Vec::new();
        leaves(prefix, j, &mut found);
        for (name, v) in found {
            out.push(setting(name, &v, origin));
        }
    };
    if let Some(J::Obj(app)) = t(&["app"]) {
        for (k, v) in app {
            match k.as_str() {
                "name" | "version" | "startup" => {}
                "features" => put("features", Some(v), Origin::Compiled),
                "runtime_features" => put("feature_flags", Some(v), Origin::File),
                "low_memory_mode" => put("storage.low_memory_mode", Some(v), Origin::File),
                "hnsw_global_config" => put("storage.hnsw_global_config", Some(v), Origin::File),
                "jwt_rbac" | "hide_jwt_dashboard" => {
                    put(&format!("service.{k}"), Some(v), Origin::File)
                }
                "system" => {
                    if let J::Obj(sys) = v {
                        // How busy the cores are is a measure, not a setting.
                        let kept: Vec<(String, J)> = sys
                            .iter()
                            .filter(|(k, _)| k != "cpu_cores_used")
                            .cloned()
                            .collect();
                        put("system", Some(&J::Obj(kept)), Origin::Host);
                    }
                }
                other => put(&format!("app.{other}"), Some(v), Origin::Reported),
            }
        }
    }
    put("cluster.enabled", t(&["cluster", "enabled"]), Origin::File);
    put("cluster", t(&["cluster", "config"]), Origin::File);
    put(
        "cluster.resharding_enabled",
        t(&["cluster", "resharding_enabled"]),
        Origin::Reported,
    );
    if let Some(J::Obj(pool)) = t(&["search_pool"]) {
        for (k, v) in pool {
            // The threads follow the machine's cores.
            let origin = if k.ends_with("_threads") {
                Origin::Host
            } else {
                Origin::Reported
            };
            put(&format!("search_pool.{k}"), Some(v), origin);
        }
    }
    let quotas = quotas.or_else(|| t(&["quota", "config"]));
    if let Some(q) = quotas {
        // Every quota, unset ones too: `PUT /quotas` sets them all.
        for key in QUOTAS {
            let v = q.get(key).cloned().unwrap_or(J::Null);
            let mut s = setting(format!("quotas.{key}"), &v, Origin::Quota);
            if s.kind.is_none() {
                s.kind = Some(if *key == "enabled" { "bool" } else { "integer" }.into());
            }
            s.default = (*key == "enabled").then(|| "false".into());
            out.push(s);
        }
    }
    out
}

/// Qdrant Cloud's clusters answer on `*.cloud.qdrant.io`.
fn edition(base: &str) -> Option<String> {
    base.to_ascii_lowercase()
        .contains(".cloud.qdrant.io")
        .then(|| "Qdrant Cloud".into())
}

impl QdrantSession {
    pub(crate) async fn settings(&self) -> Result<ServerSettings> {
        let root = self.call("GET", "/", None).await?;
        let mut out = ServerSettings {
            version: root.get("version").map(J::text).unwrap_or_default(),
            edition: edition(&self.base),
            ..Default::default()
        };
        let telemetry = match self.get("/telemetry?details_level=2").await {
            Ok(t) => Some(t),
            Err(Error::Query(e)) => {
                out.notes.push(format!(
                    "No se pudo leer la telemetría del servidor (GET /telemetry): {e}"
                ));
                None
            }
            Err(e) => return Err(e),
        };
        let quotas = match self.get("/quotas").await {
            Ok(q) => q.get("config").cloned(),
            Err(Error::Query(e)) if e.ends_with("(HTTP 404)") => {
                out.notes.push(
                    "Este servidor no tiene cuotas de recursos (GET /quotas llega con Qdrant 1.18)."
                        .into(),
                );
                None
            }
            Err(Error::Query(e)) => {
                out.notes.push(format!(
                    "No se pudieron leer las cuotas de recursos (GET /quotas): {e}"
                ));
                None
            }
            Err(e) => return Err(e),
        };
        out.settings = read_reports(&root, telemetry.as_ref(), quotas.as_ref());
        out.notes.push(
            "Qdrant informa por su API solo una parte de su configuración (la telemetría y las cuotas): \
             el resto de config/config.yaml (service, storage, wal, los optimizadores por omisión…) \
             y de sus variables QDRANT__… no se puede leer."
                .into(),
        );
        if out.edition.is_some() {
            out.notes.push(
                "En Qdrant Cloud la configuración del cluster se cambia desde su consola.".into(),
            );
        }
        Ok(out)
    }
}

/// A quota's value for `PUT /quotas`; `None` is its default (off, no
/// limit, Qdrant's margin).
fn quota_value(key: &str, value: Option<&str>) -> std::result::Result<J, String> {
    let value = value.map(str::trim).filter(|v| !v.is_empty());
    if key == "enabled" {
        return match value.map(str::to_ascii_lowercase).as_deref() {
            None | Some("false" | "off" | "0") => Ok(J::Bool(false)),
            Some("true" | "on" | "1") => Ok(J::Bool(true)),
            Some(_) => Err(format!(
                "«quotas.enabled»: «{}» no es true ni false: quedó afuera.",
                value.unwrap_or_default()
            )),
        };
    }
    let Some(v) = value else {
        return Ok(J::Null);
    };
    let min = u64::from(key != "release_margin_percent");
    match v.parse::<u64>() {
        Ok(n) if (min..=100).contains(&n) => Ok(J::Num(n.into())),
        _ => Err(format!(
            "«quotas.{key}»: «{v}» no es un porcentaje válido: quedó afuera."
        )),
    }
}

/// Settings of the configuration file (and its `QDRANT__…` variables).
fn from_file(name: &str) -> bool {
    ["feature_flags.", "storage.", "service.", "cluster."]
        .iter()
        .any(|p| name.starts_with(p))
        && name != "cluster.resharding_enabled"
}

/// `storage.low_memory_mode` → `QDRANT__STORAGE__LOW_MEMORY_MODE`.
fn env_var(name: &str) -> String {
    format!(
        "QDRANT__{}",
        name.split('.')
            .map(str::to_ascii_uppercase)
            .collect::<Vec<_>>()
            .join("__")
    )
}

/// The request that gives the server the quotas in `changes`, and a
/// warning for everything else.
pub fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut quotas: Vec<(String, J)> = Vec::new();
    let mut file = Vec::new();
    let mut fixed = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope != SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}»: Qdrant no tiene configuración por base (alcance «{}»): quedó afuera.",
                c.scope
            ));
            continue;
        }
        if let Some(key) = name.strip_prefix("quotas.") {
            if !QUOTAS.contains(&key) {
                out.warnings
                    .push(format!("«{name}» no es una cuota de Qdrant: quedó afuera."));
                continue;
            }
            match quota_value(key, c.value.as_deref()) {
                Ok(v) => quotas.push((key.to_string(), v)),
                Err(w) => out.warnings.push(w),
            }
            continue;
        }
        if from_file(name) {
            file.push(match c.value.as_deref() {
                Some(v) => format!("{name}: {v} ({}={v})", env_var(name)),
                None => format!(
                    "{name}: su valor por omisión (sacar la línea o la variable {})",
                    env_var(name)
                ),
            });
            continue;
        }
        fixed.push(name.to_string());
    }
    if !quotas.is_empty() {
        quotas.sort_by_key(|(k, _)| QUOTAS.iter().position(|q| q == k));
        let missing: Vec<&str> = QUOTAS
            .iter()
            .filter(|q| !quotas.iter().any(|(k, _)| k == *q))
            .copied()
            .collect();
        out.statements
            .push(format!("PUT /quotas\n{}", J::Obj(quotas).pretty()));
        if !missing.is_empty() {
            out.warnings.push(format!(
                "PUT /quotas reemplaza todas las cuotas: las que no van en el cuerpo ({}) vuelven a su valor por omisión; agregalas con el valor que tienen en el destino si no es ese.",
                missing.join(", ")
            ));
        }
        out.warnings.push(
            "PUT /quotas necesita Qdrant 1.18 o posterior y reparte las cuotas a todos los nodos del cluster."
                .into(),
        );
    }
    if !file.is_empty() {
        out.warnings.push(format!(
            "Qdrant toma estos valores de su archivo de configuración (config/config.yaml, o el de su RUN_MODE en config/) o de variables de entorno, y necesita reiniciar para usarlos; en Qdrant Cloud se cambian desde su consola: {}.",
            file.join("; ")
        ));
    }
    if !fixed.is_empty() {
        out.warnings.push(format!(
            "No se pueden cambiar (los informa Qdrant: las funciones con que se compiló, el equipo, lo que calcula solo): {}.",
            fixed.join(", ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Qdrant no tiene extensiones ni plugins: «{}» quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::{ExtensionChange, SettingChange, EXTENSION_INSTALL};

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    const TELEMETRY: &str = r#"{
      "app": {"name": "qdrant", "version": "1.20.2", "startup": "2026-12-05T01:42:46.840Z",
        "features": {"debug": false, "gpu": false},
        "runtime_features": {"all": false, "incremental_hnsw_building": true},
        "low_memory_mode": "disabled",
        "hnsw_global_config": {"healing_threshold": 0.3},
        "jwt_rbac": false,
        "system": {"distribution": "debian", "cores": 18, "ram_size": 16422380, "cpu_cores_used": 0.01}},
      "cluster": {"enabled": false, "resharding_enabled": false,
        "config": {"grpc_timeout_ms": 60000, "p2p": {"connection_pool_size": 2},
          "consensus": {"tick_period_ms": 100, "bootstrap_timeout_sec": 15}}},
      "search_pool": {"mode": "high_io", "high_cpu_threads": 18},
      "quota": {"config": {"enabled": false}}
    }"#;

    #[test]
    fn the_telemetry_as_the_configuration_names_it() {
        let root =
            j(r#"{"title":"qdrant - vector search engine","version":"1.20.2","commit":"23065a0"}"#);
        let quotas = j(r#"{"enabled": true, "max_disk_usage_percent": 90}"#);
        let got = read_reports(&root, Some(&j(TELEMETRY)), Some(&quotas));
        let find = |n: &str| {
            got.iter()
                .find(|s| s.name == n)
                .unwrap_or_else(|| panic!("{n} missing"))
        };
        let gpu = find("features.gpu");
        assert!(gpu.read_only);
        assert_eq!(gpu.kind.as_deref(), Some("bool"));
        let flag = find("feature_flags.incremental_hnsw_building");
        assert_eq!(flag.restart, Some(true));
        assert!(!flag.read_only);
        assert_eq!(flag.value.as_deref(), Some("true"));
        assert_eq!(
            find("storage.low_memory_mode").value.as_deref(),
            Some("disabled")
        );
        let heal = find("storage.hnsw_global_config.healing_threshold");
        assert_eq!(heal.kind.as_deref(), Some("real"));
        assert_eq!(find("service.jwt_rbac").restart, Some(true));
        let timeout = find("cluster.grpc_timeout_ms");
        assert_eq!(timeout.unit.as_deref(), Some("ms"));
        assert_eq!(timeout.kind.as_deref(), Some("integer"));
        assert_eq!(
            find("cluster.consensus.bootstrap_timeout_sec")
                .unit
                .as_deref(),
            Some("s")
        );
        assert_eq!(
            find("cluster.p2p.connection_pool_size").category.as_deref(),
            Some("cluster")
        );
        assert!(find("cluster.resharding_enabled").read_only);
        let ram = find("system.ram_size");
        assert!(ram.host_specific && ram.read_only);
        assert_eq!(ram.unit.as_deref(), Some("kB"));
        assert!(!got.iter().any(|s| s.name == "system.cpu_cores_used"));
        assert!(!got.iter().any(|s| s.name.contains("startup")));
        assert!(find("search_pool.mode").read_only);
        assert!(find("search_pool.high_cpu_threads").host_specific);
        assert!(find("commit").read_only);
        // Every quota, from GET /quotas over the telemetry's.
        assert_eq!(find("quotas.enabled").value.as_deref(), Some("true"));
        let disk = find("quotas.max_disk_usage_percent");
        assert_eq!(disk.value.as_deref(), Some("90"));
        assert_eq!(disk.unit.as_deref(), Some("%"));
        assert_eq!(disk.restart, Some(false));
        let mem = find("quotas.max_resident_memory_percent");
        assert_eq!(mem.value, None);
        assert_eq!(mem.kind.as_deref(), Some("integer"));
        assert!(got.iter().all(|s| s.scope == SCOPE_SERVER));
        // Without telemetry: the root's commit only.
        assert_eq!(read_reports(&root, None, None).len(), 1);
    }

    #[test]
    fn secrets_are_sealed() {
        let t = j(r#"{"app": {"service_api_key": "k1"}}"#);
        let got = read_reports(&J::Obj(Vec::new()), Some(&t), None);
        assert_eq!(got[0].value, None);
        assert_eq!(got[0].hash.as_deref().map(str::len), Some(64));
    }

    fn change(name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: None,
        }
    }

    #[test]
    fn quotas_go_in_one_put_the_rest_in_warnings() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change("quotas.max_disk_usage_percent", Some("90")),
                change("quotas.enabled", Some("true")),
                change("quotas.release_margin_percent", None),
                change("storage.low_memory_mode", Some("enabled")),
                change("feature_flags.all", None),
                change("features.gpu", Some("true")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "x".into(),
                kind: "plugin".into(),
                version: None,
                action: EXTENSION_INSTALL.into(),
            }],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["PUT /quotas\n{\n  \"enabled\": true,\n  \"max_disk_usage_percent\": 90,\n  \"release_margin_percent\": null\n}"]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("(max_resident_memory_percent)"));
        assert!(has("1.18"));
        assert!(has("QDRANT__STORAGE__LOW_MEMORY_MODE=enabled"));
        assert!(has("QDRANT__FEATURE_FLAGS__ALL"));
        assert!(has("config/config.yaml"));
        assert!(has("features.gpu"));
        assert!(has("«x»"));
    }

    #[test]
    fn bad_quotas_are_left_out() {
        let s = script(&SettingsChanges {
            settings: vec![
                change("quotas.max_disk_usage_percent", Some("0")),
                change("quotas.enabled", Some("maybe")),
                change("quotas.other", Some("1")),
            ],
            ..Default::default()
        })
        .unwrap();
        assert!(s.statements.is_empty());
        assert_eq!(s.warnings.len(), 3);
        // All four: no warning about the missing ones.
        let s = script(&SettingsChanges {
            settings: QUOTAS
                .iter()
                .map(|q| change(&format!("quotas.{q}"), None))
                .collect(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec!["PUT /quotas\n{\n  \"enabled\": false,\n  \"max_resident_memory_percent\": null,\n  \"max_disk_usage_percent\": null,\n  \"release_margin_percent\": null\n}"]
        );
        assert!(!s.warnings.iter().any(|w| w.contains("reemplaza")));
    }

    #[test]
    fn cloud_edition() {
        assert_eq!(
            edition("https://abc.eu-central-1-0.aws.cloud.qdrant.io:6333").as_deref(),
            Some("Qdrant Cloud")
        );
        assert_eq!(edition("http://127.0.0.1:6333"), None);
    }
}
