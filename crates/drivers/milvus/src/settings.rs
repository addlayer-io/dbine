//! "Comparar configuración" (docs/config-compare.md) on Milvus:
//!
//! - **Server:** every parameter of its configuration as the proxy has it,
//!   from the management port (`GET /api/v1/_cluster/configs`, the WebUI's
//!   API, Milvus 2.5 on): `value[Source]`, the source being Milvus's own
//!   (`FileSource`, `EnvironmentSource`, `RuntimeSource`, `EtcdSource`).
//!   Each key comes twice (`proxy.maxnamelength` and `proxymaxnamelength`),
//!   plus the environment's names: the dotted lowercase ones are kept.
//!   Milvus shows the credentials, addresses, ports and TLS files as
//!   `*****`: those are left out, counted in a note. `_cluster/info` gives
//!   the deployment (the edition) and the build.
//! - **Database:** the properties of the session's database
//!   (`databases/describe`: replicas, resource groups, quotas, forced
//!   denials, time zone…).
//! - **Script:** `databases/alter` and `databases/drop_properties` for the
//!   database's; the server's come from `milvus.yaml` (or `user.yaml`, the
//!   Helm values, the Milvus Operator's spec) and its variables, so a
//!   warning names each one.

use crate::{properties, MilvusSession};
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};
use dbine_driver_elasticsearch::json::{Obj, J};

/// How Milvus shows a value it hides.
const MASKED: &str = "*****";

/// `value[Source]` → the value and Milvus's source.
fn split_source(text: &str) -> (&str, Option<&str>) {
    if let Some((value, source)) = text
        .strip_suffix(']')
        .and_then(|rest| rest.rsplit_once('['))
    {
        if source.ends_with("Source") {
            return (value, Some(source));
        }
    }
    (text, None)
}

/// Parameters that name this deployment's hosts, ports, paths and
/// prefixes: they differ on every server by nature.
fn host_specific(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    matches!(
        last,
        "ip" | "port"
            | "internalport"
            | "webport"
            | "address"
            | "endpoints"
            | "endpoint"
            | "url"
            | "dir"
            | "nodeid"
            | "sni"
            | "bucketname"
            | "hostname"
    ) || name.contains("path")
        || name.starts_with("msgchannel.channameprefix.")
        || name.starts_with("msgchannel.subnameprefix.")
}

/// Parameters that may hold a password, a key or a token.
fn secret(name: &str) -> bool {
    [
        "password",
        "secret",
        "credential",
        "apikey",
        "accesskey",
        "token",
    ]
    .iter()
    .any(|s| name.contains(s))
        || name.ends_with(".headers")
}

/// The parameters of `_cluster/configs`, and how many Milvus hid.
pub fn read_configs(configs: &J) -> (Vec<Setting>, usize) {
    let J::Obj(o) = configs else {
        return (Vec::new(), 0);
    };
    let mut out = Vec::new();
    let mut masked = 0;
    for (key, v) in o {
        // The undotted copies and the environment's names repeat the
        // dotted ones.
        if !key.contains('.') || key.chars().any(|c| c.is_ascii_uppercase()) {
            continue;
        }
        let text = v.text();
        let (value, source) = split_source(&text);
        if value == MASKED {
            masked += 1;
            continue;
        }
        let mut s = Setting {
            category: key.split('.').next().map(str::to_string),
            source: source.map(str::to_string),
            host_specific: host_specific(key),
            ..Setting::server(key.clone(), Some(value.to_string()))
        };
        if secret(key) {
            s.seal();
        }
        out.push(s);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    (out, masked)
}

/// The proxy's node of `_cluster/info` (or the first one).
fn proxy_info(info: &J) -> Option<&J> {
    let nodes = info.get("nodes_info").and_then(J::as_arr)?;
    nodes
        .iter()
        .find(|n| n.at(&["infos", "type"]).and_then(J::as_str) == Some("proxy"))
        .or(nodes.first())
        .and_then(|n| n.get("infos"))
}

/// The deployment `_cluster/info` reports, as the edition.
pub fn deployment(info: &J) -> Option<String> {
    let mode = proxy_info(info)?
        .at(&["system_info", "deploy_mode"])?
        .text();
    Some(match mode.to_ascii_uppercase().as_str() {
        "STANDALONE" => "Standalone".into(),
        "CLUSTER" | "DISTRIBUTED" => "Cluster".into(),
        "" => return None,
        _ => mode,
    })
}

/// The build `_cluster/info` reports, as read-only settings.
pub fn build(info: &J) -> Vec<Setting> {
    let Some(sys) = proxy_info(info).and_then(|p| p.get("system_info")) else {
        return Vec::new();
    };
    ["build_version", "used_go_version"]
        .iter()
        .filter_map(|k| {
            let v = sys.get(k)?.text();
            (!v.is_empty()).then(|| Setting {
                category: Some("system_info".into()),
                read_only: true,
                ..Setting::server(format!("system_info.{k}"), Some(v))
            })
        })
        .collect()
}

/// The properties of a database's `databases/describe` data.
pub fn read_database(describe: &J) -> Vec<Setting> {
    properties::pairs(describe)
        .into_iter()
        .map(|(k, v)| Setting {
            category: Some("database".into()),
            kind: properties::kind_text(&k).map(str::to_string),
            unit: k.ends_with(".mb").then(|| "MB".into()),
            restart: Some(false),
            ..Setting::database(k, Some(v))
        })
        .collect()
}

/// Zilliz Cloud's clusters answer on `*.zillizcloud.com` / `*.zilliz.com`.
fn zilliz(base: &str) -> bool {
    base.to_ascii_lowercase().contains("zilliz")
}

impl MilvusSession {
    pub(crate) async fn settings(&self, database: Option<&str>) -> Result<ServerSettings> {
        let mut out = ServerSettings {
            version: self
                .version
                .strip_prefix("Milvus ")
                .unwrap_or_default()
                .to_string(),
            edition: zilliz(&self.base).then(|| "Zilliz Cloud".into()),
            ..Default::default()
        };
        if self.admin.is_none() {
            out.notes.push(
                "Sin el puerto de administración de Milvus en la conexión (9091 en una instalación estándar) no se leen los parámetros del servidor: solo la versión y las propiedades de la base. Zilliz Cloud no expone ese puerto."
                    .into(),
            );
        } else {
            match self.admin_json("_cluster/configs").await {
                Ok(configs) => {
                    let (settings, masked) = read_configs(&configs);
                    out.settings = settings;
                    if masked > 0 {
                        out.notes.push(format!(
                            "Milvus oculta el valor de {masked} parámetros (credenciales, direcciones, puertos, TLS): no se comparan."
                        ));
                    }
                }
                Err(Error::Query(e)) => out.notes.push(format!(
                    "No se pudieron leer los parámetros del servidor (GET /api/v1/_cluster/configs, desde Milvus 2.5): {e}"
                )),
                Err(e) => return Err(e),
            }
            if let Ok(info) = self.admin_json("_cluster/info").await {
                if out.edition.is_none() {
                    out.edition = deployment(&info);
                }
                out.settings.extend(build(&info));
                if out.version.is_empty() {
                    if let Some(v) =
                        proxy_info(&info).and_then(|p| p.at(&["system_info", "build_version"]))
                    {
                        out.version = v.text();
                    }
                }
            }
        }
        if let Some(db) = database {
            let body = properties::db_body(db, Vec::new());
            match self.data("databases/describe", &body).await {
                Ok(d) => out.settings.extend(read_database(&d)),
                Err(Error::Query(e)) => out.notes.push(format!(
                    "No se pudieron leer las propiedades de la base «{db}»: {e}"
                )),
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }
}

/// The requests that give the database the properties in `changes`, and
/// a warning for the server's parameters.
pub fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut set = Obj::new();
    let mut drop = Vec::new();
    let mut server = Vec::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        match c.scope.as_str() {
            SCOPE_SERVER => server.push(match c.value.as_deref() {
                Some(v) => format!("{name}: {v}"),
                None => format!("{name}: su valor por omisión"),
            }),
            SCOPE_DATABASE => {
                if changes.database.as_deref().is_none_or(str::is_empty) {
                    out.warnings.push(format!(
                        "«{name}» es de la base y no se indicó cuál: quedó afuera."
                    ));
                    continue;
                }
                match c.value.as_deref() {
                    None => drop.push(J::Str(name.to_string())),
                    Some(v) => match properties::checked(name, v) {
                        Ok(v) => set.push((name.to_string(), J::Str(v))),
                        Err(e) => out.warnings.push(format!("{e} Quedó afuera.")),
                    },
                }
            }
            other => out.warnings.push(format!(
                "«{name}»: alcance «{other}» desconocido: quedó afuera."
            )),
        }
    }
    if let Some(db) = changes.database.as_deref().filter(|d| !d.is_empty()) {
        if !set.is_empty() {
            out.statements.push(properties::request(
                "databases/alter",
                &properties::db_body(db, vec![("properties", J::Obj(set))]),
            ));
        }
        if !drop.is_empty() {
            out.statements.push(properties::request(
                "databases/drop_properties",
                &properties::db_body(db, vec![("propertyKeys", J::Arr(drop))]),
            ));
        }
    }
    if !server.is_empty() {
        out.warnings.push(format!(
            "Milvus toma estos parámetros de milvus.yaml (o de user.yaml, los valores de Helm o la spec del Milvus Operator) y de sus variables de entorno, y la mayoría necesita reiniciar; los que Milvus refresca en caliente también se cambian con etcdctl put <etcd.rootPath>/config/<sección>/<clave> <valor>. En Zilliz Cloud se cambian desde su consola: {}.",
            server.join("; ")
        ));
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "Milvus no tiene extensiones ni plugins: «{}» quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn the_dotted_parameters_without_the_hidden_ones() {
        let (got, masked) = read_configs(&j(r#"{
            "COMMON_STORAGETYPE": "local[EnvironmentSource]",
            "common.storagetype": "local[EnvironmentSource]",
            "commonstoragetype": "local[EnvironmentSource]",
            "proxy.maxnamelength": "255[FileSource]",
            "proxymaxnamelength": "255[FileSource]",
            "proxy.port": "*****[FileSource]",
            "minio.secretaccesskey": "*****[FileSource]",
            "localstorage.path": "/var/lib/milvus/data/[FileSource]",
            "common.security.superusers": "[FileSource]",
            "datanode.port": "*****[RuntimeSource]",
            "etcd.auth.password": "plain[FileSource]",
            "msgchannel.channameprefix.cluster": "by-dev[FileSource]",
            "log.level": "info"
        }"#));
        assert_eq!(masked, 3);
        let names: Vec<&str> = got.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "common.security.superusers",
                "common.storagetype",
                "etcd.auth.password",
                "localstorage.path",
                "log.level",
                "msgchannel.channameprefix.cluster",
                "proxy.maxnamelength",
            ]
        );
        let find = |n: &str| got.iter().find(|s| s.name == n).unwrap();
        let len = find("proxy.maxnamelength");
        assert_eq!(len.value.as_deref(), Some("255"));
        assert_eq!(len.source.as_deref(), Some("FileSource"));
        assert_eq!(len.category.as_deref(), Some("proxy"));
        assert!(!len.host_specific);
        assert_eq!(
            find("common.storagetype").source.as_deref(),
            Some("EnvironmentSource")
        );
        assert_eq!(
            find("common.security.superusers").value.as_deref(),
            Some("")
        );
        assert!(find("localstorage.path").host_specific);
        assert!(find("msgchannel.channameprefix.cluster").host_specific);
        // A secret Milvus didn't hide is sealed.
        let pw = find("etcd.auth.password");
        assert_eq!(pw.value, None);
        assert_eq!(pw.hash.as_deref().map(str::len), Some(64));
        // No source: the value as it is.
        assert_eq!(find("log.level").source, None);
        assert!(got.iter().all(|s| s.scope == SCOPE_SERVER));
    }

    #[test]
    fn the_deployment_and_the_build() {
        let info = j(r#"{"nodes_info":[
            {"infos":{"type":"rootcoord","system_info":{"deploy_mode":"STANDALONE"}}},
            {"infos":{"type":"proxy","system_info":{"deploy_mode":"CLUSTER","build_version":"2.6-20261106-72b062dd99","used_go_version":"go version go1.25.13 linux/arm64"}}}
        ]}"#);
        assert_eq!(deployment(&info).as_deref(), Some("Cluster"));
        let b = build(&info);
        assert_eq!(b.len(), 2);
        assert_eq!(b[0].name, "system_info.build_version");
        assert!(b.iter().all(|s| s.read_only));
        assert_eq!(deployment(&j("{}")), None);
        assert!(zilliz(
            "https://in03-x.serverless.gcp-us-west1.cloud.zilliz.com:443"
        ));
    }

    #[test]
    fn the_database_properties() {
        let got = read_database(&j(r#"{"dbID":1,"properties":[
            {"key":"database.diskQuota.mb","value":"1024"},
            {"key":"database.force.deny.writing","value":"false"},
            {"key":"custom","value":"x"}]}"#));
        assert_eq!(got.len(), 3);
        assert!(got.iter().all(|s| s.scope == SCOPE_DATABASE));
        assert_eq!(got[0].unit.as_deref(), Some("MB"));
        assert_eq!(got[0].kind.as_deref(), Some("real"));
        assert_eq!(got[1].kind.as_deref(), Some("bool"));
        assert_eq!(got[2].kind, None);
    }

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
    fn database_requests_and_server_warnings() {
        let s = script(&SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                change(SCOPE_DATABASE, "database.replica.number", Some("2")),
                change(
                    SCOPE_DATABASE,
                    "timezone",
                    Some("America/Argentina/Buenos_Aires"),
                ),
                change(SCOPE_DATABASE, "database.force.deny.writing", None),
                change(SCOPE_DATABASE, "database.max.collections", Some("muchas")),
                change(SCOPE_SERVER, "proxy.maxnamelength", Some("512")),
                change(SCOPE_SERVER, "quotaandlimits.enabled", None),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                "POST /v2/vectordb/databases/alter\n{\n  \"dbName\": \"ventas\",\n  \"properties\": {\n    \"database.replica.number\": \"2\",\n    \"timezone\": \"America/Argentina/Buenos_Aires\"\n  }\n}",
                "POST /v2/vectordb/databases/drop_properties\n{\n  \"dbName\": \"ventas\",\n  \"propertyKeys\": [\n    \"database.force.deny.writing\"\n  ]\n}",
            ]
        );
        let has = |t: &str| s.warnings.iter().any(|w| w.contains(t));
        assert!(has("database.max.collections"));
        assert!(has("milvus.yaml"));
        assert!(has("proxy.maxnamelength: 512"));
        assert!(has("quotaandlimits.enabled: su valor por omisión"));
        // Without the database: left out.
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![change(SCOPE_DATABASE, "timezone", Some("UTC"))],
            extensions: vec![],
        })
        .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("no se indicó"));
    }
}
