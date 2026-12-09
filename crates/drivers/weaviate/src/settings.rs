//! "Comparar configuración" (docs/config-compare.md) on Weaviate: what its
//! API reports about the server. Weaviate has no databases, so everything
//! is the server's; the collections' own settings are compared with
//! "Comparar esquemas".
//!
//! - `GET /v1/meta`: the version, the license's edition, the largest gRPC
//!   message (`grpcMaxMessageSize`), the address it listens on
//!   (`hostname`), and the modules: each one an extension, and what a
//!   module reports about itself (a backup module's folder, a vectorizer's
//!   model) its settings, `<module>.<key>`.
//! - `GET /v1/nodes`: the nodes' operational mode, their build and how
//!   many there are.
//!
//! Its configuration is its environment variables (`ENABLE_MODULES`,
//! `QUERY_DEFAULTS_LIMIT`, `PERSISTENCE_DATA_PATH`…), read when it starts,
//! plus a runtime overrides file: the API reads back only the above and
//! changes nothing, so there's no script.

use crate::WeaviateSession;
use dbine_driver::settings::{Extension, ServerSettings, Setting, SCOPE_SERVER};
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;

/// Why there's no script.
pub const NO_SCRIPT: &str = "Weaviate no cambia su configuración por la API: se fija con sus variables de entorno (ENABLE_MODULES, GRPC_MAX_MESSAGE_SIZE, OPERATIONAL_MODE…) al arrancar, o con su archivo de overrides en tiempo de ejecución.";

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

/// Settings that may hold a key or a password.
fn secret(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["apikey", "api_key", "password", "secret", "token"]
        .iter()
        .any(|s| n.contains(s))
}

/// Paths, addresses and hosts: they differ on every server by nature.
fn host_specific(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["path", "hostname", "url", "endpoint", "address"]
        .iter()
        .any(|s| n.contains(s))
}

fn setting(name: String, v: &J, category: &str) -> Setting {
    let (value, kind) = scalar(v);
    let mut s = Setting {
        category: Some(category.into()),
        kind,
        host_specific: host_specific(&name),
        ..Setting::server(name, value)
    };
    if secret(&s.name) {
        s.seal();
    }
    s
}

/// The settings and extensions of `/v1/meta` and `/v1/nodes`' answers,
/// and notes for what they show.
pub fn read_reports(meta: &J, nodes: Option<&J>) -> (Vec<Setting>, Vec<Extension>, Vec<String>) {
    let (mut settings, mut extensions, mut notes) = (Vec::new(), Vec::new(), Vec::new());
    if let J::Obj(o) = meta {
        for (k, v) in o {
            match k.as_str() {
                "version" | "license" | "modules" => {}
                "grpcMaxMessageSize" => settings.push(Setting {
                    unit: Some("B".into()),
                    restart: Some(true),
                    description: Some(
                        "El mayor mensaje gRPC que acepta (variable GRPC_MAX_MESSAGE_SIZE).".into(),
                    ),
                    ..setting(k.clone(), v, "server")
                }),
                // The address it listens on, from its command line.
                "hostname" => settings.push(Setting {
                    read_only: true,
                    ..setting(k.clone(), v, "server")
                }),
                _ => {
                    let mut found = Vec::new();
                    leaves(k, v, &mut found);
                    settings.extend(found.into_iter().map(|(n, v)| Setting {
                        read_only: true,
                        ..setting(n, &v, "server")
                    }));
                }
            }
        }
    }
    if let Some(J::Obj(mods)) = meta.get("modules") {
        for (id, m) in mods {
            extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name: id.clone(),
                version: m.get("version").map(J::text).filter(|v| !v.is_empty()),
                kind: "module".into(),
                status: None,
            });
            let J::Obj(fields) = m else { continue };
            for (k, v) in fields {
                if matches!(k.as_str(), "name" | "documentationHref" | "version") {
                    continue;
                }
                let mut found = Vec::new();
                leaves(&format!("{id}.{k}"), v, &mut found);
                settings.extend(found.into_iter().map(|(n, v)| Setting {
                    restart: Some(true),
                    ..setting(n, &v, "modules")
                }));
            }
        }
    }
    let list = nodes
        .and_then(|n| n.get("nodes"))
        .and_then(J::as_arr)
        .unwrap_or_default();
    if !list.is_empty() {
        let field = |key: &str| -> Vec<(String, String)> {
            list.iter()
                .filter_map(|n| {
                    let v = n.get(key)?.text();
                    Some((n.get("name").map(J::text).unwrap_or_default(), v))
                })
                .collect()
        };
        // One value when every node agrees, else each node's.
        let joined = |values: &[(String, String)]| -> Option<String> {
            let first = &values.first()?.1;
            Some(if values.iter().all(|(_, v)| v == first) {
                first.clone()
            } else {
                values
                    .iter()
                    .map(|(n, v)| format!("{n}={v}"))
                    .collect::<Vec<_>>()
                    .join(",")
            })
        };
        if let Some(mode) = joined(&field("operationalMode")) {
            settings.push(Setting {
                category: Some("nodes".into()),
                kind: Some("enum".into()),
                restart: Some(true),
                description: Some(
                    "Lo que acepta el nodo: lecturas, escrituras o ambas (variable OPERATIONAL_MODE)."
                        .into(),
                ),
                ..Setting::server("operationalMode", Some(mode))
            });
        }
        if let Some(hash) = joined(&field("gitHash")) {
            settings.push(Setting {
                category: Some("nodes".into()),
                read_only: true,
                ..Setting::server("gitHash", Some(hash))
            });
        }
        settings.push(Setting {
            category: Some("nodes".into()),
            kind: Some("integer".into()),
            read_only: true,
            ..Setting::server("nodes", Some(list.len().to_string()))
        });
        let versions = field("version");
        if versions.iter().any(|(_, v)| *v != versions[0].1) {
            notes.push(format!(
                "Los nodos tienen versiones distintas: {}.",
                versions
                    .iter()
                    .map(|(n, v)| format!("{n} {v}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    (settings, extensions, notes)
}

/// The edition: Weaviate Cloud by its host, else the license's.
fn edition(base: &str, meta: &J) -> Option<String> {
    let host = base.to_ascii_lowercase();
    if host.contains("weaviate.cloud") || host.contains("weaviate.network") {
        return Some("Weaviate Cloud".into());
    }
    meta.at(&["license", "edition"])
        .map(J::text)
        .filter(|e| !e.is_empty())
}

impl WeaviateSession {
    pub(crate) async fn settings(&self) -> Result<ServerSettings> {
        let meta = self.get("/v1/meta").await?;
        let mut out = ServerSettings {
            version: meta.get("version").map(J::text).unwrap_or_default(),
            edition: edition(&self.base, &meta),
            ..Default::default()
        };
        let nodes = match self.get("/v1/nodes").await {
            Ok(n) => Some(n),
            Err(Error::Query(e)) => {
                out.notes.push(format!(
                    "No se pudieron leer los nodos (GET /v1/nodes): {e}"
                ));
                None
            }
            Err(e) => return Err(e),
        };
        let (settings, extensions, notes) = read_reports(&meta, nodes.as_ref());
        out.settings = settings;
        out.extensions = extensions;
        out.notes.extend(notes);
        out.notes.push(
            "Weaviate no expone por la API sus variables de entorno (QUERY_DEFAULTS_LIMIT, PERSISTENCE_DATA_PATH, AUTHENTICATION_*, los módulos por omisión…) ni su archivo de overrides: solo se lee lo que informan /v1/meta y /v1/nodes."
                .into(),
        );
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    #[test]
    fn meta_and_nodes() {
        let meta = j(
            r#"{"grpcMaxMessageSize":104858000,"hostname":"http://[::]:8080",
            "license":{"documentationHref":"https://docs.weaviate.io","edition":"community"},
            "modules":{"backup-filesystem":{"backupsPath":"/tmp/backups"},
              "text2vec-openai":{"documentationHref":"https://x","name":"OpenAI Module"},
              "text2vec-transformers":{"model":{"_name_or_path":"all-MiniLM","max_length":512}}},
            "version":"1.41.0"}"#,
        );
        let nodes = j(r#"{"nodes":[
            {"name":"node1","version":"1.41.0","gitHash":"4026ba9","operationalMode":"ReadWrite"},
            {"name":"node2","version":"1.40.0","gitHash":"4026ba9","operationalMode":"ReadOnly"}]}"#);
        let (s, e, notes) = read_reports(&meta, Some(&nodes));
        let find = |n: &str| {
            s.iter()
                .find(|x| x.name == n)
                .unwrap_or_else(|| panic!("{n} missing"))
        };
        let grpc = find("grpcMaxMessageSize");
        assert_eq!(grpc.unit.as_deref(), Some("B"));
        assert_eq!(grpc.kind.as_deref(), Some("integer"));
        assert_eq!(grpc.restart, Some(true));
        let host = find("hostname");
        assert!(host.host_specific && host.read_only);
        assert!(find("backup-filesystem.backupsPath").host_specific);
        assert_eq!(
            find("text2vec-transformers.model._name_or_path")
                .value
                .as_deref(),
            Some("all-MiniLM")
        );
        assert_eq!(
            find("operationalMode").value.as_deref(),
            Some("node1=ReadWrite,node2=ReadOnly")
        );
        assert_eq!(find("gitHash").value.as_deref(), Some("4026ba9"));
        assert_eq!(find("nodes").value.as_deref(), Some("2"));
        assert!(!s.iter().any(|x| x.name.contains("documentationHref")));
        assert_eq!(
            e.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            [
                "backup-filesystem",
                "text2vec-openai",
                "text2vec-transformers"
            ]
        );
        assert!(e
            .iter()
            .all(|x| x.kind == "module" && x.scope == SCOPE_SERVER));
        assert!(notes[0].contains("node2 1.40.0"));
        assert_eq!(
            edition("http://localhost:8080", &meta).as_deref(),
            Some("community")
        );
        assert_eq!(
            edition("https://abc.c0.europe-west3.gcp.weaviate.cloud", &meta).as_deref(),
            Some("Weaviate Cloud")
        );
    }

    #[test]
    fn a_module_secret_is_sealed() {
        let meta = j(r#"{"modules":{"m":{"apiKey":"sk-1"}}}"#);
        let (s, _, _) = read_reports(&meta, None);
        assert_eq!(s[0].name, "m.apiKey");
        assert_eq!(s[0].value, None);
        assert!(s[0].hash.is_some());
    }
}
