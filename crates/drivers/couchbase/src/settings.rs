//! "Comparar configuración" (docs/config-compare.md) on Couchbase Server,
//! read from the cluster manager's REST API (port 8091):
//!
//! - **Version and edition:** `GET /pools` (`implementationVersion`,
//!   `isEnterprise`, `configProfile`).
//! - **Cluster:** the memory quotas of `GET /pools/default`, and every
//!   value of the settings endpoints (`/settings/autoFailover`,
//!   `/settings/autoCompaction`, `/settings/indexes`,
//!   `/settings/querySettings`, `/settings/security`, `/internalSettings`…)
//!   named `endpoint.key` (nested keys dotted). Endpoints of Enterprise
//!   Edition answer 400 on Community and are skipped; one the user can't
//!   read goes to the notes.
//! - **Services** (Data, Query, Index, Search, Analytics, Eventing,
//!   Backup) running on the nodes, as the extensions, with the nodes'
//!   version.
//! - **Database** (the session's bucket): the settings "Propiedades"
//!   edits (`ramQuota`, `replicaNumber`, `evictionPolicy`, `maxTTL`…) and
//!   the ones fixed at creation (`bucketType`, `storageBackend`,
//!   `conflictResolutionType`…).
//!
//! No script: Couchbase changes its settings only through REST
//! (`POST /settings/…`, `POST /pools/default/buckets/{bucket}`) or
//! `couchbase-cli`, and the editor speaks SQL++.
//!
//! The SMTP password of the alerts and any `*password` / `*secret` /
//! `*token` are sealed; directories, hosts, ports and the cluster's name
//! are host-specific.

use crate::{encode, CbSession};
use dbine_driver::settings::{Extension, ServerSettings, Setting, SCOPE_SERVER};
use dbine_driver::{Error, Result};
use serde_json::Value;

/// The settings endpoints read, with the prefix of their names.
const ENDPOINTS: &[(&str, &str)] = &[
    ("autoFailover", "/settings/autoFailover"),
    ("autoReprovision", "/settings/autoReprovision"),
    ("autoCompaction", "/settings/autoCompaction"),
    ("indexes", "/settings/indexes"),
    ("querySettings", "/settings/querySettings"),
    ("curlWhitelist", "/settings/querySettings/curlWhitelist"),
    ("security", "/settings/security"),
    ("passwordPolicy", "/settings/passwordPolicy"),
    ("logRedaction", "/settings/logRedaction"),
    ("audit", "/settings/audit"),
    ("alerts", "/settings/alerts"),
    ("stats", "/settings/stats"),
    ("rebalance", "/settings/rebalance"),
    ("retryRebalance", "/settings/retryRebalance"),
    ("dataService", "/settings/dataService"),
    ("analytics", "/settings/analytics"),
    ("metrics", "/settings/metrics"),
    ("internalSettings", "/internalSettings"),
];

/// Values that are state, not configuration (how many failovers ran…).
const STATE: &[&str] = &["autoFailover.count", "autoReprovision.count"];

/// The cluster-wide memory quotas of `/pools/default`, in MB.
const QUOTAS: &[&str] = &[
    "memoryQuota",
    "indexMemoryQuota",
    "ftsMemoryQuota",
    "cbasMemoryQuota",
    "eventingMemoryQuota",
    "queryMemoryQuota",
];

/// Units Couchbase's documentation gives.
const UNITS: &[(&str, &str)] = &[
    ("autoFailover.timeout", "s"),
    ("querySettings.queryTmpSpaceSize", "MB"),
    ("querySettings.queryMemoryQuota", "MB"),
    ("indexes.memorySnapshotInterval", "ms"),
    ("indexes.stableSnapshotInterval", "ms"),
    ("security.intCredsRotationInterval", "ms"),
    ("autoCompaction.purgeInterval", "d"),
    ("ramQuota", "MB"),
    ("maxTTL", "s"),
    ("expiryPagerSleepTime", "s"),
    ("historyRetentionSeconds", "s"),
    ("historyRetentionBytes", "B"),
    ("magmaSeqTreeDataBlockSize", "B"),
];

fn leaf(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase()
}

fn secret(name: &str) -> bool {
    let l = leaf(name);
    matches!(
        l.as_str(),
        "pass" | "password" | "secret" | "token" | "apikey"
    ) || l.ends_with("password")
        || l.ends_with("secret")
        || l.ends_with("token")
}

fn host_specific(name: &str) -> bool {
    let l = leaf(name);
    name == "clusterName"
        || ["dir", "path", "host", "hostname", "port"]
            .iter()
            .any(|s| l.ends_with(s))
}

/// A value as text with its kind: lists of strings comma-separated, other
/// arrays and objects as JSON.
fn text(v: &Value) -> (Option<String>, &'static str) {
    match v {
        Value::Null => (None, "string"),
        Value::Bool(b) => (Some(b.to_string()), "bool"),
        Value::Number(n) if n.is_i64() || n.is_u64() => (Some(n.to_string()), "integer"),
        Value::Number(n) => (Some(n.to_string()), "real"),
        Value::String(s) => (Some(s.clone()), "string"),
        Value::Array(a) if a.iter().all(Value::is_string) => (
            Some(
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            "list",
        ),
        other => (Some(other.to_string()), "string"),
    }
}

/// `v`'s leaves as `prefix.key.subkey`.
fn flatten(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
    match v {
        Value::Object(o) if !o.is_empty() => {
            for (k, x) in o {
                flatten(&format!("{prefix}.{k}"), x, out);
            }
        }
        other => out.push((prefix.to_string(), other.clone())),
    }
}

/// One cluster setting.
fn setting(category: &str, name: String, value: &Value) -> Setting {
    let (value, kind) = text(value);
    let mut s = Setting {
        category: Some(category.into()),
        unit: UNITS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, u)| u.to_string()),
        kind: Some(kind.into()),
        host_specific: host_specific(&name),
        ..Setting::server(name, value)
    };
    if kind == "string" && secret(&s.name) {
        s.seal();
    }
    s
}

/// The settings of one endpoint's reply.
fn endpoint(prefix: &str, reply: &Value) -> Vec<Setting> {
    let mut leaves = Vec::new();
    // The compaction thresholds come wrapped: their names leave it out.
    let reply = match (prefix, reply) {
        ("autoCompaction", Value::Object(o)) => {
            let mut o = o.clone();
            if let Some(Value::Object(inner)) = o.remove("autoCompactionSettings") {
                o.extend(inner);
            }
            Value::Object(o)
        }
        _ => reply.clone(),
    };
    flatten(prefix, &reply, &mut leaves);
    leaves
        .into_iter()
        .filter(|(n, _)| !STATE.contains(&n.as_str()))
        .map(|(n, v)| setting(prefix, n, &v))
        .collect()
}

/// Edition: Couchbase's words for it.
fn edition(pools: &Value) -> Option<String> {
    let enterprise = pools.get("isEnterprise").and_then(Value::as_bool)?;
    Some(
        if enterprise {
            "Enterprise Edition"
        } else {
            "Community Edition"
        }
        .into(),
    )
}

/// `8.0.2-5503-community` → `8.0.2-5503`.
fn version(implementation: &str) -> String {
    implementation
        .trim_end_matches("-community")
        .trim_end_matches("-enterprise")
        .trim_end_matches("-columnar")
        .to_string()
}

/// A refused read: an endpoint of the other edition or of another
/// version is skipped (`None`), one the user can't read becomes a note; a
/// lost connection is the error.
fn refused(e: Error) -> Result<Option<String>> {
    if e.is_connect() || matches!(e, Error::Cancelled) {
        return Err(e);
    }
    let m = e.to_string();
    if m.contains("requires enterprise edition")
        || m.starts_with("HTTP 404")
        || m.contains("Not found")
    {
        Ok(None)
    } else {
        Ok(Some(m))
    }
}

pub(crate) async fn read(s: &CbSession, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings::default();
    let pools = s.cancel.run(s.conn.mgmt_get("/pools")).await?;
    out.version = version(
        pools
            .get("implementationVersion")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    out.edition = edition(&pools);
    if let Some(p) = pools.get("configProfile").and_then(Value::as_str) {
        out.settings.push(Setting {
            category: Some("pools".into()),
            kind: Some("string".into()),
            read_only: true,
            ..Setting::server("configProfile", Some(p.into()))
        });
    }
    let mut refusals = Vec::new();
    match s.cancel.run(s.conn.mgmt_get("/pools/default")).await {
        Ok(d) => {
            for q in QUOTAS {
                if let Some(v) = d.get(*q) {
                    out.settings.push(Setting {
                        unit: Some("MB".into()),
                        ..setting("pools/default", q.to_string(), v)
                    });
                }
            }
            if let Some(n) = d.get("clusterName") {
                out.settings
                    .push(setting("pools/default", "clusterName".into(), n));
            }
            let mut services: Vec<(String, Option<String>)> = Vec::new();
            for node in d
                .get("nodes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let v = node.get("version").and_then(Value::as_str).map(version);
                for svc in node
                    .get("services")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if !services.iter().any(|(n, _)| n == svc) {
                        services.push((svc.to_string(), v.clone()));
                    }
                }
            }
            services.sort();
            for (name, version) in services {
                out.extensions.push(Extension {
                    scope: SCOPE_SERVER.into(),
                    name,
                    version,
                    kind: "service".into(),
                    status: None,
                });
            }
        }
        Err(e) => {
            if let Some(m) = refused(e)? {
                refusals.push(format!("/pools/default ({m})"));
            }
        }
    }
    for (prefix, path) in ENDPOINTS {
        match s.cancel.run(s.conn.mgmt_get(path)).await {
            Ok(v) => out.settings.extend(endpoint(prefix, &v)),
            Err(e) => {
                if let Some(m) = refused(e)? {
                    refusals.push(format!("{path} ({m})"));
                }
            }
        }
    }
    if !refusals.is_empty() {
        out.notes
            .push(format!("No se pudieron leer: {}.", refusals.join("; ")));
    }
    if let Some(bucket) = database.filter(|b| !b.is_empty()) {
        read_bucket(s, bucket, &mut out).await?;
    }
    Ok(out)
}

/// The bucket's settings: the editable ones and those fixed at creation.
async fn read_bucket(s: &CbSession, bucket: &str, out: &mut ServerSettings) -> Result<()> {
    let path = format!("/pools/default/buckets/{}", encode(bucket));
    let b = match s.cancel.run(s.conn.mgmt_get(&path)).await {
        Ok(b) => b,
        Err(e) => {
            if let Some(m) = refused(e)? {
                out.notes.push(format!("No se pudo leer el bucket ({m})."));
            }
            return Ok(());
        }
    };
    for (param, group, value, kind) in crate::properties::compare_values(&b) {
        out.settings.push(Setting {
            category: Some(if group.is_empty() { "Bucket" } else { group }.into()),
            kind: Some(kind.into()),
            unit: UNITS
                .iter()
                .find(|(n, _)| *n == param)
                .map(|(_, u)| u.to_string()),
            ..Setting::database(param, Some(value))
        });
    }
    for key in [
        "bucketType",
        "storageBackend",
        "conflictResolutionType",
        "numVBuckets",
        "replicaIndex",
    ] {
        if let Some(v) = b.get(key) {
            let (value, kind) = text(v);
            out.settings.push(Setting {
                category: Some("Bucket".into()),
                kind: Some(kind.into()),
                read_only: true,
                ..Setting::database(key, value)
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn endpoints_flatten() {
        let s = endpoint(
            "autoCompaction",
            &json!({
                "autoCompactionSettings": {
                    "parallelDBAndViewCompaction": false,
                    "databaseFragmentationThreshold": {"percentage": 30, "size": "undefined"},
                },
                "purgeInterval": 3
            }),
        );
        let mut names: Vec<&str> = s.iter().map(|x| x.name.as_str()).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "autoCompaction.databaseFragmentationThreshold.percentage",
                "autoCompaction.databaseFragmentationThreshold.size",
                "autoCompaction.parallelDBAndViewCompaction",
                "autoCompaction.purgeInterval",
            ]
        );
        let g = |n: &str| s.iter().find(|x| x.name == n).unwrap();
        assert_eq!(g("autoCompaction.purgeInterval").unit.as_deref(), Some("d"));
        assert_eq!(
            g("autoCompaction.parallelDBAndViewCompaction")
                .kind
                .as_deref(),
            Some("bool")
        );

        let s = endpoint(
            "alerts",
            &json!({"recipients": ["root@localhost"], "emailServer": {"user": "", "pass": "x", "host": "smtp", "port": 25}}),
        );
        let g = |n: &str| s.iter().find(|x| x.name == n).unwrap();
        assert_eq!(g("alerts.recipients").kind.as_deref(), Some("list"));
        assert_eq!(g("alerts.emailServer.pass").value, None);
        assert!(g("alerts.emailServer.pass").hash.is_some());
        assert!(g("alerts.emailServer.host").host_specific);
        assert!(g("alerts.emailServer.port").host_specific);

        let s = endpoint(
            "autoFailover",
            &json!({"enabled": true, "timeout": 120, "count": 0}),
        );
        assert_eq!(s.len(), 2);
        let t = s.iter().find(|x| x.name == "autoFailover.timeout").unwrap();
        assert_eq!(t.unit.as_deref(), Some("s"));
        // Not a secret: the algorithm's name.
        let s = endpoint("security", &json!({"passwordHashAlg": "argon2id"}));
        assert_eq!(s[0].value.as_deref(), Some("argon2id"));
        let s = endpoint("querySettings", &json!({"queryTmpSpaceDir": "/opt/tmp"}));
        assert!(s[0].host_specific);
    }

    #[test]
    fn version_and_edition() {
        assert_eq!(version("8.0.2-5503-community"), "8.0.2-5503");
        assert_eq!(version("7.6.2-3721-enterprise"), "7.6.2-3721");
        assert_eq!(
            edition(&json!({"isEnterprise": true})).as_deref(),
            Some("Enterprise Edition")
        );
        assert_eq!(edition(&json!({})), None);
        assert!(refused(Error::Query(
            "HTTP 400 Bad Request: This http API endpoint requires enterprise edition".into()
        ))
        .unwrap()
        .is_none());
        assert!(
            refused(Error::Query("Sin permiso en el cluster manager: x".into()))
                .unwrap()
                .is_some()
        );
        assert!(refused(Error::Connect("x".into())).is_err());
    }
}
