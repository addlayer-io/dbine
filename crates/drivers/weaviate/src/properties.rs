//! "Propiedades" of the server's one database
//! ([`dbine_driver::Session::database_properties`]): what `GET /v1/meta`
//! says about the server (version, host name, license edition, the largest
//! gRPC message) and its modules, each with its name or its settings (a
//! backup module's folder). Read-only: Weaviate's settings are its
//! environment variables, read when it starts; the API changes none.

use dbine_driver::{DatabaseProperties, PropertyInfo};
use dbine_driver_elasticsearch::json::J;

const SERVER: &str = "Servidor";
const MODULES: &str = "Módulos";

fn fact(group: &str, label: &str, value: String) -> PropertyInfo {
    PropertyInfo {
        group: group.into(),
        label: label.into(),
        value,
    }
}

/// Bytes as MiB or GiB.
pub fn size_text(bytes: f64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes >= 1024.0 * MIB {
        format!("{:.1} GiB", bytes / (1024.0 * MIB))
    } else if bytes >= MIB {
        format!("{:.0} MiB", bytes / MIB)
    } else {
        format!("{bytes:.0} B")
    }
}

/// What a module says about itself: its name, else its settings.
fn module_text(v: &J) -> String {
    if let Some(n) = v.get("name").and_then(J::as_str).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    match v {
        J::Obj(o) if !o.is_empty() => o
            .iter()
            .filter(|(k, _)| k != "documentationHref")
            .map(|(k, x)| format!("{k}: {}", x.text()))
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    }
}

/// The properties, from `meta` (`GET /v1/meta`).
pub fn properties(meta: &J) -> DatabaseProperties {
    let mut p = DatabaseProperties::default();
    let text = |key: &str| meta.get(key).map(J::text).filter(|t| !t.is_empty());
    if let Some(v) = text("version") {
        p.info.push(fact(SERVER, "Versión", v));
    }
    if let Some(h) = text("hostname") {
        p.info.push(fact(SERVER, "Dirección del servidor", h));
    }
    if let Some(e) = meta.at(&["license", "edition"]).map(J::text) {
        p.info.push(fact(SERVER, "Edición", e));
    }
    if let Some(n) = meta.get("grpcMaxMessageSize").and_then(J::as_u64) {
        p.info
            .push(fact(SERVER, "Mensaje gRPC más grande", size_text(n as f64)));
    }
    let modules = match meta.get("modules") {
        Some(J::Obj(m)) => m.as_slice(),
        _ => &[],
    };
    p.info.push(fact(
        MODULES,
        "Módulos activos",
        if modules.is_empty() {
            "ninguno".into()
        } else {
            modules.len().to_string()
        },
    ));
    for (id, v) in modules {
        p.info.push(fact(MODULES, id, module_text(v)));
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_facts_and_its_modules() {
        let meta = J::parse(
            r#"{"grpcMaxMessageSize":104858000,"hostname":"http://[::]:8080","license":{"documentationHref":"https://x","edition":"community"},
                "modules":{"backup-filesystem":{"backupsPath":"/tmp/backups"},"generative-openai":{"documentationHref":"https://y","name":"Generative Search - OpenAI"}},
                "version":"1.41.0"}"#,
        )
        .unwrap();
        let p = properties(&meta);
        let got: Vec<(&str, &str, &str)> = p
            .info
            .iter()
            .map(|i| (i.group.as_str(), i.label.as_str(), i.value.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (SERVER, "Versión", "1.41.0"),
                (SERVER, "Dirección del servidor", "http://[::]:8080"),
                (SERVER, "Edición", "community"),
                (SERVER, "Mensaje gRPC más grande", "100 MiB"),
                (MODULES, "Módulos activos", "2"),
                (MODULES, "backup-filesystem", "backupsPath: /tmp/backups"),
                (MODULES, "generative-openai", "Generative Search - OpenAI"),
            ]
        );
        // Nothing to change: Weaviate's settings are its environment.
        assert!(p.fields.is_empty() && p.values.is_empty());
        let bare = properties(&J::parse(r#"{"version":"1.20.0","modules":{}}"#).unwrap());
        assert_eq!(bare.info.last().unwrap().value, "ninguno");
    }
}
