//! "Comparar configuración" (docs/config-compare.md) for Phoenix and a
//! generic Avatica server. Neither has SQL that reads or changes server
//! settings, so:
//!
//! - **Avatica** (both): what the server's JDBC metadata reports
//!   (`databaseProperties`: product and driver versions, the default
//!   isolation, the SQL keywords and function lists…), as read-only
//!   settings.
//! - **Phoenix:** HBase's configuration as its Master's web UI serves it
//!   (`/conf?format=json`: `hbase-site.xml` over the defaults, the
//!   `phoenix.*` properties among them), each with the file it comes from.
//!   YARN's and MapReduce's defaults, which HBase loads but doesn't use, are
//!   left out. The Master is the one the connection names ("Master de
//!   HBase") or `http://<host>:16010`.
//!
//! No script: HBase's configuration is `hbase-site.xml` on every server
//! (a few properties reload with the HBase shell's `update_config`), and
//! Phoenix's client properties go in the client's `hbase-site.xml`.

use crate::{text, PhoenixSession, Req, Resp};
use dbine_driver::settings::{ServerSettings, Setting};
use dbine_driver::Result;
use serde_json::Value;
use std::time::Duration;

const CONF_TIMEOUT: Duration = Duration::from_secs(5);

/// HBase loads the Hadoop defaults of every module; YARN's and MapReduce's
/// don't apply to it.
fn not_hbase(key: &str) -> bool {
    ["yarn.", "mapreduce.", "mapred.", "map."]
        .iter()
        .any(|p| key.starts_with(p))
}

/// Properties that may hold a password or a key.
fn secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("password")
        || k.contains("secret")
        || k.contains("credential")
        || k.ends_with("access.key")
        || k.contains("account.key")
        || k.ends_with(".token")
}

/// Paths, ports, addresses and names of this host or cluster.
fn host_specific(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [
        ".port",
        ".address",
        "-address",
        ".hostname",
        ".dir",
        ".dirs",
        ".path",
        ".file",
        ".keytab",
        "rootdir",
        ".quorum",
        ".bindaddress",
        ".interface",
        "defaultfs",
    ]
    .iter()
    .any(|s| k.ends_with(s))
        || k.contains(".port.")
        || k.contains("principal")
        || k == "mapreduce.task.attempt.id"
}

/// A value's kind, from its text.
fn guess_kind(v: &str) -> &'static str {
    if v == "true" || v == "false" {
        "bool"
    } else if v.parse::<i64>().is_ok() {
        "integer"
    } else if v.parse::<f64>().is_ok() && v.contains('.') {
        "real"
    } else {
        "string"
    }
}

/// `/conf?format=json`'s properties as settings.
pub(crate) fn hbase_conf(conf: &Value) -> Vec<Setting> {
    let mut out: Vec<Setting> = conf
        .get("properties")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let key = p.get("key")?.as_str()?.to_string();
            if not_hbase(&key) {
                return None;
            }
            let value = p.get("value").map(text);
            let mut s = Setting {
                category: key.split('.').next().map(str::to_string),
                kind: value.as_deref().map(|v| guess_kind(v).to_string()),
                source: p
                    .get("resource")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                host_specific: host_specific(&key),
                ..Setting::server(key, value)
            };
            if secret(&s.name) {
                s.seal();
            }
            Some(s)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The JDBC metadata's properties as read-only settings (the function and
/// keyword lists as lists).
pub(crate) fn jdbc(props: &[(String, Value)]) -> Vec<Setting> {
    let mut out: Vec<Setting> = props
        .iter()
        .map(|(k, v)| {
            let value = (!v.is_null()).then(|| text(v));
            let kind = match v {
                Value::Bool(_) => "bool",
                Value::Number(_) => "integer",
                _ if k.ends_with("_FUNCTIONS") || k.ends_with("KEYWORDS") => "list",
                _ => "string",
            };
            Setting {
                category: Some("Avatica (JDBC)".into()),
                kind: Some(kind.into()),
                source: Some("databaseProperties".into()),
                read_only: true,
                ..Setting::server(k.clone(), value)
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn prop(props: &[(String, Value)], name: &str) -> Option<String> {
    props
        .iter()
        .find(|(k, _)| k.ends_with(name))
        .map(|(_, v)| text(v))
        .filter(|v| !v.is_empty())
}

pub(crate) async fn read(s: &mut PhoenixSession) -> Result<ServerSettings> {
    let props = match s.client.call(Req::DatabaseProperties).await? {
        Resp::Properties(p) => p,
        _ => Vec::new(),
    };
    let mut out = ServerSettings {
        version: prop(&props, "PRODUCT_VERSION").unwrap_or_default(),
        edition: prop(&props, "PRODUCT_NAME"),
        settings: jdbc(&props),
        ..Default::default()
    };
    if out.version.is_empty() {
        out.notes
            .push("El servidor no informó su versión (databaseProperties).".into());
    }
    if s.generic {
        out.notes.push(
            "Avatica no tiene una forma de leer la configuración del servidor: solo se compara \
             lo que informan sus metadatos JDBC."
                .into(),
        );
        return Ok(out);
    }
    let Some(master) = s.hbase.master.clone() else {
        out.notes.push(
            "No se encontró el Master de HBase: indicá su interfaz web en «Master de HBase» \
             para comparar la configuración de HBase."
                .into(),
        );
        return Ok(out);
    };
    let url = format!("{master}/conf?format=json");
    let conf = async {
        let r = s
            .client
            .http
            .get(&url)
            .timeout(CONF_TIMEOUT)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let r = r.error_for_status().map_err(|e| e.to_string())?;
        r.json::<Value>().await.map_err(|e| e.to_string())
    }
    .await;
    match conf {
        Ok(conf) => {
            let hbase = hbase_conf(&conf);
            if let Some(v) = hbase
                .iter()
                .find(|x| x.name == "hbase.defaults.for.version")
                .and_then(|x| x.value.clone())
            {
                out.edition = Some(format!(
                    "{} (HBase {v})",
                    out.edition.as_deref().unwrap_or("Apache Phoenix")
                ));
            }
            out.settings.extend(hbase);
        }
        Err(e) => out.notes.push(format!(
            "No se pudo leer la configuración de HBase en {url}: {e}. Indicá la interfaz web \
             del Master en «Master de HBase»."
        )),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hbase_properties() {
        let conf = json!({"properties": [
            {"key": "hbase.regionserver.handler.count", "value": "30", "isFinal": false, "resource": "hbase-default.xml"},
            {"key": "phoenix.schema.isNamespaceMappingEnabled", "value": "true", "isFinal": false, "resource": "hbase-site.xml"},
            {"key": "hbase.rootdir", "value": "file:///data/hbase", "isFinal": false, "resource": "hbase-site.xml"},
            {"key": "hbase.master.info.port", "value": "16010", "isFinal": false, "resource": "programatically"},
            {"key": "fs.s3a.secret.key", "value": "abc", "isFinal": false, "resource": "core-site.xml"},
            {"key": "yarn.nodemanager.keytab", "value": "/etc/krb5.keytab", "isFinal": false, "resource": "yarn-default.xml"},
        ]});
        let s = hbase_conf(&conf);
        let get = |n: &str| s.iter().find(|x| x.name == n);
        let h = get("hbase.regionserver.handler.count").unwrap();
        assert_eq!(h.kind.as_deref(), Some("integer"));
        assert_eq!(h.source.as_deref(), Some("hbase-default.xml"));
        assert_eq!(h.category.as_deref(), Some("hbase"));
        assert!(!h.host_specific);
        let p = get("phoenix.schema.isNamespaceMappingEnabled").unwrap();
        assert_eq!(p.kind.as_deref(), Some("bool"));
        assert!(get("hbase.rootdir").unwrap().host_specific);
        assert!(get("hbase.master.info.port").unwrap().host_specific);
        let secret = get("fs.s3a.secret.key").unwrap();
        assert_eq!(secret.value, None);
        assert!(secret.hash.is_some());
        assert!(get("yarn.nodemanager.keytab").is_none());
    }

    #[test]
    fn jdbc_properties() {
        let s = jdbc(&[
            ("GET_DATABASE_PRODUCT_VERSION".into(), json!("5.0")),
            ("GET_DEFAULT_TRANSACTION_ISOLATION".into(), json!(2)),
            ("GET_NUMERIC_FUNCTIONS".into(), json!("ABS,CEIL")),
            ("SUPPORTS_TRANSACTIONS".into(), json!(true)),
        ]);
        assert!(s.iter().all(|x| x.read_only));
        let get = |n: &str| s.iter().find(|x| x.name == n).unwrap();
        assert_eq!(get("GET_NUMERIC_FUNCTIONS").kind.as_deref(), Some("list"));
        assert_eq!(get("SUPPORTS_TRANSACTIONS").kind.as_deref(), Some("bool"));
        assert_eq!(
            get("GET_DEFAULT_TRANSACTION_ISOLATION").value.as_deref(),
            Some("2")
        );
    }
}
