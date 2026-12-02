//! "Propiedades" of a Chroma database
//! ([`dbine_driver::Session::database_properties`]): what Chroma says about
//! it (its id, tenant and collections), about the server (the API version,
//! the largest batch, base64 embeddings) and about the connection's key
//! (`/auth/identity`: its user, tenant and the databases it reaches). All
//! read-only: a Chroma database has only its name, which doesn't change
//! (`alter_database` says so).

use crate::ChromaSession;
use dbine_driver::{DatabaseProperties, PropertyInfo, Result};
use dbine_driver_elasticsearch::json::J;

/// What the properties read, each `None` when the server didn't answer.
#[derive(Default)]
pub struct Inputs<'a> {
    pub database: &'a str,
    pub version: &'a str,
    /// `GET /api/v2/tenants/<t>/databases/<d>`.
    pub info: Option<&'a J>,
    /// `GET /api/v2/tenants/<t>`.
    pub tenant: Option<&'a J>,
    pub collections: Option<u64>,
    /// `GET /api/v2/pre-flight-checks`.
    pub preflight: Option<&'a J>,
    /// `GET /api/v2/auth/identity`.
    pub identity: Option<&'a J>,
}

pub fn properties(i: &Inputs) -> DatabaseProperties {
    let mut p = DatabaseProperties::default();
    let mut fact = |group: &str, label: &str, value: String| {
        p.info.push(PropertyInfo {
            group: group.into(),
            label: label.into(),
            value,
        })
    };
    let text = |j: Option<&J>, key: &str| {
        j.and_then(|j| j.get(key))
            .filter(|v| !matches!(v, J::Null))
            .map(J::text)
            .filter(|v| !v.is_empty())
    };
    fact("", "Base de datos", i.database.to_string());
    if let Some(id) = text(i.info, "id") {
        fact("", "Id", id);
    }
    if let Some(t) = text(i.info, "tenant").or_else(|| text(i.tenant, "name")) {
        fact("", "Tenant", t);
    }
    if let Some(n) = i.collections {
        fact("", "Colecciones", n.to_string());
    }
    fact("Servidor", "Versión de la API", i.version.to_string());
    if let Some(n) = text(i.preflight, "max_batch_size") {
        fact("Servidor", "Registros por pedido, como máximo", n);
    }
    if let Some(b) = i
        .preflight
        .and_then(|p| p.get("supports_base64_encoding"))
        .and_then(J::as_bool)
    {
        fact(
            "Servidor",
            "Embeddings en base64",
            if b { "sí" } else { "no" }.into(),
        );
    }
    if let Some(r) = text(i.tenant, "resource_name") {
        fact("Tenant", "Nombre de recurso", r);
    }
    if let Some(u) = text(i.identity, "user_id") {
        fact("Clave de API", "Usuario", u);
    }
    if let Some(t) = text(i.identity, "tenant") {
        fact("Clave de API", "Tenant", t);
    }
    if let Some(dbs) = i
        .identity
        .and_then(|w| w.get("databases"))
        .and_then(J::as_arr)
    {
        let names: Vec<String> = dbs.iter().map(J::text).collect();
        fact("Clave de API", "Bases que alcanza", names.join(", "));
    }
    p
}

impl ChromaSession {
    pub(crate) async fn database_props(&self, database: &str) -> Result<DatabaseProperties> {
        let api = crate::paths::API;
        let tenant_path = format!("{api}/tenants/{}", crate::paths::seg(&self.tenant));
        // The database itself: an error when it isn't there.
        let info = self
            .call(
                "GET",
                &crate::paths::database_path(&self.tenant, database),
                None,
            )
            .await?;
        let tenant = self.call("GET", &tenant_path, None).await.ok();
        let collections = self.collections_count(database).await.ok();
        let preflight = self
            .call("GET", &format!("{api}/pre-flight-checks"), None)
            .await
            .ok();
        let identity = self
            .call("GET", &format!("{api}/auth/identity"), None)
            .await
            .ok();
        Ok(properties(&Inputs {
            database,
            version: &self.version,
            info: Some(&info),
            tenant: tenant.as_ref(),
            collections,
            preflight: preflight.as_ref(),
            identity: identity.as_ref(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    fn value<'a>(p: &'a DatabaseProperties, group: &str, label: &str) -> Option<&'a str> {
        p.info
            .iter()
            .find(|i| i.group == group && i.label == label)
            .map(|i| i.value.as_str())
    }

    #[test]
    fn the_database_the_server_and_the_key() {
        let info = j(
            r#"{"id":"5c3b0f8e-0000-4000-8000-000000000001","name":"docs","tenant":"default_tenant"}"#,
        );
        let tenant = j(r#"{"name":"default_tenant","resource_name":null}"#);
        let pre = j(r#"{"max_batch_size":5461,"supports_base64_encoding":false}"#);
        let who = j(
            r#"{"user_id":"","tenant":"default_tenant","databases":["default_database","docs"]}"#,
        );
        let p = properties(&Inputs {
            database: "docs",
            version: "Chroma 1.0.0",
            info: Some(&info),
            tenant: Some(&tenant),
            collections: Some(4),
            preflight: Some(&pre),
            identity: Some(&who),
        });
        // Nothing to change.
        assert!(p.fields.is_empty() && p.values.is_empty());
        assert_eq!(value(&p, "", "Base de datos"), Some("docs"));
        assert_eq!(
            value(&p, "", "Id"),
            Some("5c3b0f8e-0000-4000-8000-000000000001")
        );
        assert_eq!(value(&p, "", "Tenant"), Some("default_tenant"));
        assert_eq!(value(&p, "", "Colecciones"), Some("4"));
        assert_eq!(
            value(&p, "Servidor", "Versión de la API"),
            Some("Chroma 1.0.0")
        );
        assert_eq!(
            value(&p, "Servidor", "Registros por pedido, como máximo"),
            Some("5461")
        );
        assert_eq!(value(&p, "Servidor", "Embeddings en base64"), Some("no"));
        assert_eq!(
            value(&p, "Clave de API", "Bases que alcanza"),
            Some("default_database, docs")
        );
        assert_eq!(value(&p, "Clave de API", "Tenant"), Some("default_tenant"));
        // No user, no resource name: not shown.
        assert_eq!(value(&p, "Clave de API", "Usuario"), None);
        assert_eq!(value(&p, "Tenant", "Nombre de recurso"), None);
    }

    #[test]
    fn chroma_cloud_names_more() {
        let tenant = j(r#"{"name":"t-1","resource_name":"acme"}"#);
        let who = j(r#"{"user_id":"u-9","tenant":"t-1","databases":["*"]}"#);
        let p = properties(&Inputs {
            database: "prod",
            version: "Chroma 1.0.0",
            tenant: Some(&tenant),
            identity: Some(&who),
            ..Default::default()
        });
        assert_eq!(value(&p, "Tenant", "Nombre de recurso"), Some("acme"));
        assert_eq!(value(&p, "Clave de API", "Usuario"), Some("u-9"));
        assert_eq!(value(&p, "Clave de API", "Bases que alcanza"), Some("*"));
        // What wasn't read isn't made up.
        assert_eq!(value(&p, "", "Id"), None);
        assert_eq!(value(&p, "", "Colecciones"), None);
        assert_eq!(value(&p, "", "Base de datos"), Some("prod"));
    }
}
