//! Users, roles and permissions: what the connection's key may do
//! (`Session::permissions`, from `GET /v1/users/own-info`) and, with RBAC
//! on (`AUTHORIZATION_RBAC_ENABLED`), the server's roles and users as
//! principals and their permissions as grants, and the console requests
//! that change them (`Driver::security_script`).
//!
//! - RBAC is on when the built-in `viewer` role exists:
//!   `GET /v1/authz/roles/viewer` answers 200, or 403 to a key that can't
//!   read roles; 404 without RBAC.
//! - Roles: `GET /v1/authz/roles`, each with its permissions (an action and
//!   its scope: a collection, a tenant, an alias, a role, users…). The
//!   built-in ones (root, admin, viewer, read-only,
//!   operator_metadata_reader) are system.
//! - Users: the database users (`GET /v1/users/db`, with
//!   `AUTHENTICATION_DB_USERS_ENABLED`) and the API-key users of the
//!   configuration, which only show through the roles they hold
//!   (`GET /v1/authz/roles/<r>/user-assignments`), plus the connection's own.
//! - Weaviate gives permissions to roles, never to users directly: a user's
//!   grants are its roles', with `via`.

use crate::TENANT;
use dbine_driver::{
    kinds, Access, Error, Grant, ObjectRef, Permissions, Principal, PrincipalKind, Privilege,
    Result, SecurityAction, SecuritySpec,
};
use dbine_driver_elasticsearch::json::J;

/// Weaviate's built-in roles.
pub const BUILT_IN: [&str; 5] = [
    "root",
    "admin",
    "viewer",
    "read-only",
    "operator_metadata_reader",
];

/// The reason without RBAC.
pub const NO_RBAC: &str = "Este servidor de Weaviate no tiene RBAC (AUTHORIZATION_RBAC_ENABLED=false): no hay roles ni permisos que mostrar, y el acceso lo dan solo las claves de API de la configuración (AUTHENTICATION_APIKEY_ALLOWED_KEYS) u OIDC.";

/// Every action of Weaviate's RBAC, in the order its docs list them.
pub const ACTIONS: &[&str] = &[
    "read_collections",
    "create_collections",
    "update_collections",
    "delete_collections",
    "read_data",
    "create_data",
    "update_data",
    "delete_data",
    "read_tenants",
    "create_tenants",
    "update_tenants",
    "delete_tenants",
    "read_aliases",
    "create_aliases",
    "update_aliases",
    "delete_aliases",
    "read_backups",
    "manage_backups",
    "read_nodes",
    "read_cluster",
    "read_replicate",
    "create_replicate",
    "update_replicate",
    "delete_replicate",
    "read_roles",
    "create_roles",
    "update_roles",
    "delete_roles",
    "read_users",
    "create_users",
    "update_users",
    "delete_users",
    "assign_and_revoke_users",
    "read_groups",
    "assign_and_revoke_groups",
];

/// What an action applies to: its domain, and whether it can be scoped to
/// a collection.
fn domain(action: &str) -> (&'static str, bool) {
    let scoped = |d| (d, true);
    match action.rsplit('_').next().unwrap_or_default() {
        "collections" => scoped("collections"),
        "data" => scoped("data"),
        "tenants" => scoped("tenants"),
        "aliases" => scoped("aliases"),
        "backups" => scoped("backups"),
        "nodes" => scoped("nodes"),
        "replicate" => scoped("replicate"),
        "roles" => ("roles", false),
        "users" => ("users", false),
        "groups" => ("groups", false),
        "namespaces" => ("namespaces", false),
        _ => ("", false),
    }
}

pub fn spec() -> SecuritySpec {
    SecuritySpec {
        privileges: ACTIONS.to_vec(),
        object_kinds: vec!["", kinds::COLLECTION],
        create_user: true,
        create_role: true,
        passwords: false,
        membership: true,
        per_database: false,
    }
}

fn texts(j: Option<&J>) -> Vec<String> {
    j.and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .map(J::text)
        .collect()
}

/// Whether a scope value covers everything.
fn all(v: Option<&J>) -> bool {
    v.and_then(J::as_str).is_none_or(|s| s == "*")
}

/// A permission as a grant: its action and what it covers (`None`: every
/// collection, or the whole server).
pub fn grant(p: &J, via: Option<&str>) -> Option<Grant> {
    let action = p.get("action")?.as_str()?.to_string();
    let (d, _) = domain(&action);
    let scope = (!d.is_empty()).then(|| p.get(d)).flatten();
    let (object, object_kind) = match d {
        "collections" | "data" | "backups" | "nodes" | "replicate" => {
            let c = scope.and_then(|s| s.get("collection"));
            let tenant = scope.and_then(|s| s.get("tenant"));
            match (all(c), all(tenant)) {
                (true, true) => (None, None),
                (false, true) => (c.map(J::text), Some(kinds::COLLECTION.to_string())),
                (_, false) => (
                    Some(format!(
                        "{}/{}",
                        c.map(J::text).unwrap_or_else(|| "*".into()),
                        tenant.map(J::text).unwrap_or_default()
                    )),
                    Some(TENANT.to_string()),
                ),
            }
        }
        "tenants" => {
            let c = scope.and_then(|s| s.get("collection"));
            let t = scope.and_then(|s| s.get("tenant"));
            match (all(c), all(t)) {
                (true, true) => (None, None),
                (false, true) => (c.map(J::text), Some(kinds::COLLECTION.to_string())),
                _ => (
                    Some(format!(
                        "{}/{}",
                        c.map(J::text).unwrap_or_else(|| "*".into()),
                        t.map(J::text).unwrap_or_default()
                    )),
                    Some(TENANT.to_string()),
                ),
            }
        }
        "aliases" => {
            let a = scope.and_then(|s| s.get("alias"));
            let c = scope.and_then(|s| s.get("collection"));
            if !all(a) {
                (a.map(J::text), Some(crate::ALIAS.to_string()))
            } else if !all(c) {
                (c.map(J::text), Some(kinds::COLLECTION.to_string()))
            } else {
                (None, None)
            }
        }
        "roles" => match scope.and_then(|s| s.get("role")) {
            r if all(r) => (None, None),
            r => (r.map(J::text), Some("role".into())),
        },
        "users" => match scope.and_then(|s| s.get("users")) {
            u if all(u) => (None, None),
            u => (u.map(J::text), Some("user".into())),
        },
        "groups" => match scope.and_then(|s| s.get("group")) {
            g if all(g) => (None, None),
            g => (g.map(J::text), Some("group".into())),
        },
        _ => (None, None),
    };
    Some(Grant {
        privilege: action,
        object,
        object_kind,
        grantable: false,
        denied: false,
        via: via.map(str::to_string),
    })
}

/// The grants of a role of `GET /v1/authz/roles`.
pub fn role_grants(role: &J, via: Option<&str>) -> Vec<Grant> {
    role.get("permissions")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| grant(p, via))
        .collect()
}

/// A user and the roles it holds.
pub struct User {
    pub name: String,
    pub roles: Vec<String>,
    /// How it signs in, as Weaviate says (`db_user`, `db_env_user`, `oidc`).
    pub kind: Option<String>,
    pub active: Option<bool>,
    pub created: Option<String>,
}

/// The users: the database users, those the roles' assignments name
/// (`(role, its user-assignments)`), and the connection's own.
pub fn users(db_users: &J, assignments: &[(String, J)], own: Option<&str>) -> Vec<User> {
    let mut out: Vec<User> = Vec::new();
    for u in db_users.as_arr().unwrap_or_default() {
        let Some(id) = u.get("userId").and_then(J::as_str) else {
            continue;
        };
        out.push(User {
            name: id.to_string(),
            roles: texts(u.get("roles")),
            kind: u.get("dbUserType").map(J::text),
            active: u.get("active").and_then(J::as_bool),
            created: u.get("createdAt").map(J::text),
        });
    }
    for (role, list) in assignments {
        for a in list.as_arr().unwrap_or_default() {
            let Some(id) = a.get("userId").and_then(J::as_str) else {
                continue;
            };
            let kind = a.get("userType").map(J::text);
            match out.iter_mut().find(|u| u.name == id) {
                Some(u) => {
                    if !u.roles.contains(role) {
                        u.roles.push(role.clone());
                    }
                    if u.kind.is_none() {
                        u.kind = kind;
                    }
                }
                None => out.push(User {
                    name: id.to_string(),
                    roles: vec![role.clone()],
                    kind,
                    active: None,
                    created: None,
                }),
            }
        }
    }
    if let Some(me) = own.filter(|m| !out.iter().any(|u| u.name == *m)) {
        out.push(User {
            name: me.to_string(),
            roles: Vec::new(),
            kind: None,
            active: None,
            created: None,
        });
    }
    out.sort_by_key(|u| u.name.to_lowercase());
    out
}

fn kind_text(k: &str) -> &str {
    match k {
        "db_user" => "usuario de la base (clave generada por Weaviate)",
        "db_env_user" => "clave de API de la configuración",
        "oidc" => "OIDC",
        other => other,
    }
}

/// The principals: every role, then every user.
pub fn principals(roles: &J, users: &[User]) -> Vec<Principal> {
    let mut out = Vec::new();
    for r in roles.as_arr().unwrap_or_default() {
        let Some(name) = r.get("name").and_then(J::as_str) else {
            continue;
        };
        let count = r
            .get("permissions")
            .and_then(J::as_arr)
            .map_or(0, <[J]>::len);
        out.push(Principal {
            name: name.to_string(),
            kind: PrincipalKind::Role,
            can_login: Some(false),
            superuser: Some(matches!(name, "root" | "admin")),
            disabled: None,
            member_of: Vec::new(),
            details: vec![("Permisos".into(), count.to_string())],
            system: BUILT_IN.contains(&name),
        });
    }
    for u in users {
        let mut details = Vec::new();
        if let Some(k) = &u.kind {
            details.push(("Autenticación".to_string(), kind_text(k).to_string()));
        }
        if let Some(c) = &u.created {
            details.push(("Creado".into(), c.clone()));
        }
        out.push(Principal {
            name: u.name.clone(),
            kind: PrincipalKind::User,
            can_login: Some(u.active != Some(false)),
            superuser: Some(u.roles.iter().any(|r| r == "root")),
            disabled: u.active.map(|a| !a),
            member_of: u.roles.clone(),
            details,
            // An API-key user of the configuration can't be dropped here.
            system: u.kind.as_deref() == Some("db_env_user"),
        });
    }
    out
}

/// The privileges this server can grant: the actions of its `root` role
/// (`GET /v1/authz/roles/root`) when readable, else [`ACTIONS`].
pub fn privileges(root: Option<&J>) -> Vec<Privilege> {
    let mut names: Vec<String> = root
        .map(|r| {
            r.get("permissions")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(|p| p.get("action").and_then(J::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        names = ACTIONS.iter().map(|a| a.to_string()).collect();
    }
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let on = if domain(&name).1 {
                vec![String::new(), kinds::COLLECTION.to_string()]
            } else {
                vec![String::new()]
            };
            Privilege { name, on }
        })
        .collect()
}

/// What the connection may do, from `own` (`GET /v1/users/own-info`):
/// nothing is known without RBAC (everything stays on).
pub fn from_own(own: Option<&J>, rbac: bool) -> Permissions {
    let Some(own) = own.filter(|_| rbac) else {
        return Permissions::default();
    };
    let actions: Vec<String> = own
        .get("roles")
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .flat_map(|r| {
            r.get("permissions")
                .and_then(J::as_arr)
                .unwrap_or_default()
                .iter()
                .filter_map(|p| p.get("action").and_then(J::as_str).map(str::to_string))
        })
        .collect();
    let has = |a: &str| actions.iter().any(|x| x == a);
    let security = has("create_roles") || has("update_roles") || has("assign_and_revoke_users");
    Permissions {
        backup: Access::check(has("manage_backups"), "manage_backups"),
        restore: Access::check(
            has("manage_backups") && has("create_collections"),
            "manage_backups y create_collections",
        ),
        manage_security: Access::check(
            security,
            "create_roles, update_roles o assign_and_revoke_users",
        ),
        ..Permissions::default()
    }
}

/// Whether `name` follows Weaviate's rule for role and user names.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'))
}

/// A user's name, checked.
fn check_user(name: &str) -> Result<()> {
    if valid_name(name) {
        return Ok(());
    }
    Err(Error::Query(format!(
        "«{name}» no es un nombre de usuario válido en Weaviate: letras, números, -, _, . y @."
    )))
}

/// A role's name, checked.
fn check_role(name: &str) -> Result<()> {
    if valid_name(name) {
        return Ok(());
    }
    Err(Error::Query(format!(
        "«{name}» no es un nombre de rol válido en Weaviate: letras, números, -, _, . y @."
    )))
}

/// The permission JSON of `action` on `object` (`None`: everything).
pub fn permission(action: &str, object: Option<&ObjectRef>) -> Result<J> {
    if !ACTIONS.contains(&action) {
        return Err(Error::Query(format!(
            "«{action}» no es un permiso de Weaviate."
        )));
    }
    let (d, scoped) = domain(action);
    let s = |v: &str| J::Str(v.to_string());
    let (collection, tenant, alias) = match object {
        None => ("*".to_string(), "*".to_string(), "*".to_string()),
        Some(_) if !scoped => {
            return Err(Error::Query(format!(
                "«{action}» se da sobre todo el servidor, no sobre un objeto."
            )))
        }
        Some(o) if o.kind == TENANT => {
            let (c, t) = crate::class::split_tenant(&o.name);
            (c.to_string(), t.unwrap_or("*").to_string(), "*".to_string())
        }
        Some(o) if o.kind == crate::ALIAS => ("*".into(), "*".into(), o.name.clone()),
        Some(o) => (o.name.clone(), "*".into(), "*".into()),
    };
    let scope = match d {
        "collections" => vec![("collection", s(&collection))],
        "data" => vec![
            ("collection", s(&collection)),
            ("tenant", s(&tenant)),
            ("object", s("*")),
        ],
        "tenants" => vec![("collection", s(&collection)), ("tenant", s(&tenant))],
        "aliases" => vec![("collection", s(&collection)), ("alias", s(&alias))],
        "backups" => vec![("collection", s(&collection))],
        "nodes" => vec![("collection", s(&collection)), ("verbosity", s("verbose"))],
        "replicate" => vec![("collection", s(&collection)), ("shard", s("*"))],
        "roles" => vec![("role", s("*")), ("scope", s("all"))],
        "users" => vec![("users", s("*"))],
        "groups" => vec![("group", s("*")), ("groupType", s("oidc"))],
        _ => Vec::new(),
    };
    let mut o = vec![("action".to_string(), s(action))];
    if !d.is_empty() {
        o.push((
            d.to_string(),
            J::Obj(scope.into_iter().map(|(k, v)| (k.to_string(), v)).collect()),
        ));
    }
    Ok(J::Obj(o))
}

fn permissions_body(privileges: &[String], object: Option<&ObjectRef>) -> Result<String> {
    if privileges.is_empty() {
        return Err(Error::Query("Elegí al menos un permiso.".into()));
    }
    let list = privileges
        .iter()
        .map(|p| permission(p, object))
        .collect::<Result<Vec<J>>>()?;
    Ok(J::Obj(vec![("permissions".into(), J::Arr(list))]).pretty())
}

fn roles_body(role: &str) -> String {
    J::Obj(vec![
        ("roles".into(), J::Arr(vec![J::Str(role.to_string())])),
        ("userType".into(), J::Str("db".into())),
    ])
    .pretty()
}

pub fn script(action: &SecurityAction) -> Result<String> {
    Ok(match action {
        SecurityAction::CreateUser { name, password } => {
            check_user(name)?;
            if password.as_deref().is_some_and(|p| !p.is_empty()) {
                return Err(Error::Unsupported("Weaviate genera la clave de API de cada usuario: la muestra una sola vez, en la respuesta de la petición que lo crea.".into()));
            }
            format!("POST /v1/users/db/{name}\n")
        }
        SecurityAction::CreateRole { name } => {
            check_role(name)?;
            let body = J::Obj(vec![
                ("name".into(), J::Str(name.clone())),
                ("permissions".into(), J::Arr(Vec::new())),
            ]);
            format!("POST /v1/authz/roles\n{}\n", body.pretty())
        }
        SecurityAction::Drop { name, kind } => {
            match kind {
                PrincipalKind::Role => {
                    check_role(name)?;
                    if BUILT_IN.contains(&name.as_str()) {
                        return Err(Error::Query(format!(
                            "«{name}» es un rol de Weaviate: no se puede borrar."
                        )));
                    }
                    format!("DELETE /v1/authz/roles/{name}\n")
                }
                PrincipalKind::User => {
                    check_user(name)?;
                    format!("DELETE /v1/users/db/{name}\n")
                }
            }
        }
        SecurityAction::SetPassword { name, .. } => {
            return Err(Error::Unsupported(format!(
                "Weaviate no toma contraseñas: genera las claves de API. Para darle a «{name}» una clave nueva, POST /v1/users/db/{name}/rotate-key (la vieja deja de servir)."
            )))
        }
        SecurityAction::SetLogin { name, enabled } => {
            check_user(name)?;
            format!(
                "POST /v1/users/db/{name}/{}\n",
                if *enabled { "activate" } else { "deactivate" }
            )
        }
        SecurityAction::Grant {
            privileges,
            object,
            to,
            grantable,
        } => {
            check_role(to)?;
            if *grantable {
                return Err(Error::Unsupported(
                    "Weaviate no tiene permisos «con opción de otorgar»: quien tiene update_roles da cualquier permiso que él mismo tenga.".into(),
                ));
            }
            format!(
                "POST /v1/authz/roles/{to}/add-permissions\n{}\n",
                permissions_body(privileges, object.as_ref())?
            )
        }
        SecurityAction::Revoke {
            privileges,
            object,
            from,
        } => {
            check_role(from)?;
            format!(
                "POST /v1/authz/roles/{from}/remove-permissions\n{}\n",
                permissions_body(privileges, object.as_ref())?
            )
        }
        SecurityAction::AddMember { role, member } => {
            check_role(role)?;
            check_user(member)?;
            format!("POST /v1/authz/users/{member}/assign\n{}\n", roles_body(role))
        }
        SecurityAction::RemoveMember { role, member } => {
            check_role(role)?;
            check_user(member)?;
            format!("POST /v1/authz/users/{member}/revoke\n{}\n", roles_body(role))
        }
    })
}

impl crate::WeaviateSession {
    /// Whether the server has RBAC (see the module's doc).
    pub(crate) async fn rbac(&self) -> bool {
        let status = self
            .client
            .get(format!("{}/v1/authz/roles/viewer", self.base))
            .send()
            .await
            .map(|r| r.status().as_u16());
        matches!(status, Ok(200 | 401 | 403))
    }

    async fn need_rbac(&self) -> Result<()> {
        if self.rbac().await {
            Ok(())
        } else {
            Err(Error::Unsupported(NO_RBAC.into()))
        }
    }

    pub(crate) async fn key_permissions(&self) -> Result<Permissions> {
        let own = self.get("/v1/users/own-info").await.ok();
        Ok(from_own(own.as_ref(), self.rbac().await))
    }

    async fn all_users(&self, roles: &J) -> Result<Vec<User>> {
        // Without AUTHENTICATION_DB_USERS_ENABLED the list is refused: only
        // the configuration's API-key users remain, through their roles.
        let db = self
            .get("/v1/users/db?includeLastUsedTime=true")
            .await
            .unwrap_or(J::Arr(Vec::new()));
        let mut assignments = Vec::new();
        for r in roles.as_arr().unwrap_or_default() {
            let Some(name) = r.get("name").and_then(J::as_str) else {
                continue;
            };
            if let Ok(list) = self
                .get(&format!("/v1/authz/roles/{name}/user-assignments"))
                .await
            {
                assignments.push((name.to_string(), list));
            }
        }
        let own = self.get("/v1/users/own-info").await.ok();
        let me = own
            .as_ref()
            .and_then(|o| o.get("username"))
            .and_then(J::as_str);
        Ok(users(&db, &assignments, me))
    }

    pub(crate) async fn principal_list(&self) -> Result<Vec<Principal>> {
        self.need_rbac().await?;
        let roles = self.get("/v1/authz/roles").await?;
        let users = self.all_users(&roles).await?;
        Ok(principals(&roles, &users))
    }

    /// A user's grants through its roles, or a role's own. A user and a
    /// role with the same name: the user's.
    pub(crate) async fn grant_list(&self, principal: &str) -> Result<Vec<Grant>> {
        self.need_rbac().await?;
        let roles = self.get("/v1/authz/roles").await?;
        let users = self.all_users(&roles).await?;
        let role = |name: &str| {
            roles
                .as_arr()
                .unwrap_or_default()
                .iter()
                .find(|r| r.get("name").and_then(J::as_str) == Some(name))
                .cloned()
        };
        if let Some(u) = users.iter().find(|u| u.name == principal) {
            let mut out = Vec::new();
            for r in &u.roles {
                if let Some(j) = role(r) {
                    out.extend(role_grants(&j, Some(r)));
                }
            }
            return Ok(out);
        }
        Ok(role(principal)
            .map(|r| role_grants(&r, None))
            .unwrap_or_default())
    }

    pub(crate) async fn privilege_list(&self) -> Result<Vec<Privilege>> {
        self.need_rbac().await?;
        let root = self.get("/v1/authz/roles/root").await.ok();
        Ok(privileges(root.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROLES: &str = r#"[
      {"name":"root","permissions":[{"action":"manage_backups","backups":{"collection":"*"}},{"action":"read_cluster"},{"action":"create_roles","roles":{"role":"*","scope":"all"}}]},
      {"name":"viewer","permissions":[{"action":"read_data","data":{"collection":"*","object":"*","tenant":"*"}}]},
      {"name":"editors","permissions":[
        {"action":"update_data","data":{"collection":"Article","object":"*","tenant":"*"}},
        {"action":"read_tenants","tenants":{"collection":"Book","tenant":"acme"}},
        {"action":"read_aliases","aliases":{"alias":"Live","collection":"*"}},
        {"action":"read_users","users":{"users":"ana"}}]}]"#;

    fn obj(kind: &str, name: &str) -> ObjectRef {
        ObjectRef {
            kind: kind.into(),
            schema: None,
            name: name.into(),
        }
    }

    #[test]
    fn roles_and_users_as_principals() {
        let roles = J::parse(ROLES).unwrap();
        let db = J::parse(r#"[{"userId":"ana","roles":["editors"],"active":false,"dbUserType":"db_user","createdAt":"2026-11-29T00:00:00Z"}]"#).unwrap();
        let assignments = vec![
            ("root".to_string(), J::parse(r#"[{"userId":"admin","userType":"db_env_user"}]"#).unwrap()),
            ("viewer".to_string(), J::parse(r#"[{"userId":"reader","userType":"db_env_user"},{"userId":"ana","userType":"db_user"}]"#).unwrap()),
        ];
        let u = users(&db, &assignments, Some("me"));
        let names: Vec<&str> = u.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["admin", "ana", "me", "reader"]);
        assert_eq!(u[1].roles, ["editors", "viewer"]);
        let p = principals(&roles, &u);
        let root = p.iter().find(|x| x.name == "root").unwrap();
        assert_eq!(root.kind, PrincipalKind::Role);
        assert!(root.system && root.superuser == Some(true));
        let editors = p.iter().find(|x| x.name == "editors").unwrap();
        assert!(!editors.system);
        assert_eq!(editors.details, [("Permisos".to_string(), "4".to_string())]);
        let admin = p
            .iter()
            .find(|x| x.name == "admin" && x.kind == PrincipalKind::User)
            .unwrap();
        assert!(admin.system && admin.superuser == Some(true));
        assert_eq!(admin.member_of, ["root"]);
        let ana = p.iter().find(|x| x.name == "ana").unwrap();
        assert_eq!(
            (ana.disabled, ana.can_login, ana.system),
            (Some(true), Some(false), false)
        );
        assert!(ana
            .details
            .iter()
            .any(|(k, v)| k == "Autenticación" && v.starts_with("usuario de la base")));
    }

    #[test]
    fn permissions_as_grants() {
        let roles = J::parse(ROLES).unwrap();
        let g = role_grants(&roles.as_arr().unwrap()[2], Some("editors"));
        let got: Vec<(&str, Option<&str>, Option<&str>)> = g
            .iter()
            .map(|x| {
                (
                    x.privilege.as_str(),
                    x.object.as_deref(),
                    x.object_kind.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("update_data", Some("Article"), Some(kinds::COLLECTION)),
                ("read_tenants", Some("Book/acme"), Some(TENANT)),
                ("read_aliases", Some("Live"), Some(crate::ALIAS)),
                ("read_users", Some("ana"), Some("user")),
            ]
        );
        assert!(g.iter().all(|x| x.via.as_deref() == Some("editors")));
        // Everything is the whole server.
        let root = role_grants(&roles.as_arr().unwrap()[0], None);
        assert!(root.iter().all(|x| x.object.is_none() && x.via.is_none()));
    }

    #[test]
    fn the_privileges_follow_the_server() {
        let roles = J::parse(ROLES).unwrap();
        let p = privileges(Some(&roles.as_arr().unwrap()[0]));
        assert_eq!(
            p.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            ["manage_backups", "read_cluster", "create_roles"]
        );
        assert_eq!(p[0].on, ["", kinds::COLLECTION]);
        assert_eq!(p[1].on, [""]);
        assert_eq!(privileges(None).len(), ACTIONS.len());
    }

    #[test]
    fn what_the_key_may_do() {
        let own = J::parse(r#"{"username":"admin","roles":[{"name":"root","permissions":[{"action":"manage_backups"},{"action":"create_collections"},{"action":"create_roles"}]}]}"#).unwrap();
        let p = from_own(Some(&own), true);
        assert_eq!(
            (p.backup, p.restore, p.manage_security),
            (Access::Allowed, Access::Allowed, Access::Allowed)
        );
        assert_eq!(p.kill_session, Access::Unknown);
        let reader = J::parse(r#"{"username":"reader","roles":null}"#).unwrap();
        let p = from_own(Some(&reader), true);
        assert!(p.backup.is_denied() && p.restore.is_denied() && p.manage_security.is_denied());
        // Without RBAC nothing is known: everything stays on.
        assert_eq!(from_own(Some(&reader), false), Permissions::default());
        assert_eq!(from_own(None, true), Permissions::default());
    }

    fn compact(s: &str) -> (String, String) {
        let (line, body) = s.trim_end().split_once('\n').unwrap_or((s.trim_end(), ""));
        (
            line.to_string(),
            if body.is_empty() {
                String::new()
            } else {
                J::parse(body).unwrap().compact()
            },
        )
    }

    #[test]
    fn the_scripts() {
        let s = |a: SecurityAction| script(&a).map(|x| compact(&x));
        assert_eq!(
            s(SecurityAction::CreateRole {
                name: "editors".into()
            })
            .unwrap(),
            (
                "POST /v1/authz/roles".into(),
                r#"{"name":"editors","permissions":[]}"#.into()
            )
        );
        assert_eq!(
            s(SecurityAction::Grant {
                privileges: vec!["read_data".into(), "read_collections".into()],
                object: Some(obj(kinds::COLLECTION, "Article")),
                to: "editors".into(),
                grantable: false,
            })
            .unwrap(),
            (
                "POST /v1/authz/roles/editors/add-permissions".into(),
                r#"{"permissions":[{"action":"read_data","data":{"collection":"Article","tenant":"*","object":"*"}},{"action":"read_collections","collections":{"collection":"Article"}}]}"#.into()
            )
        );
        assert_eq!(
            s(SecurityAction::Revoke {
                privileges: vec!["read_cluster".into(), "manage_backups".into()],
                object: None,
                from: "editors".into(),
            })
            .unwrap(),
            (
                "POST /v1/authz/roles/editors/remove-permissions".into(),
                r#"{"permissions":[{"action":"read_cluster"},{"action":"manage_backups","backups":{"collection":"*"}}]}"#.into()
            )
        );
        assert_eq!(
            s(SecurityAction::AddMember {
                role: "viewer".into(),
                member: "reader".into()
            })
            .unwrap(),
            (
                "POST /v1/authz/users/reader/assign".into(),
                r#"{"roles":["viewer"],"userType":"db"}"#.into()
            )
        );
        assert_eq!(
            s(SecurityAction::RemoveMember {
                role: "viewer".into(),
                member: "reader".into()
            })
            .unwrap()
            .0,
            "POST /v1/authz/users/reader/revoke"
        );
        assert_eq!(
            s(SecurityAction::CreateUser {
                name: "ana".into(),
                password: None
            })
            .unwrap()
            .0,
            "POST /v1/users/db/ana"
        );
        assert_eq!(
            s(SecurityAction::SetLogin {
                name: "ana".into(),
                enabled: false
            })
            .unwrap()
            .0,
            "POST /v1/users/db/ana/deactivate"
        );
        assert_eq!(
            s(SecurityAction::Drop {
                name: "editors".into(),
                kind: PrincipalKind::Role
            })
            .unwrap()
            .0,
            "DELETE /v1/authz/roles/editors"
        );
        for bad in [
            SecurityAction::Drop {
                name: "viewer".into(),
                kind: PrincipalKind::Role,
            },
            SecurityAction::CreateRole { name: "a/b".into() },
            SecurityAction::Grant {
                privileges: vec!["drop_everything".into()],
                object: None,
                to: "r".into(),
                grantable: false,
            },
            SecurityAction::Grant {
                privileges: vec!["read_cluster".into()],
                object: Some(obj(kinds::COLLECTION, "A")),
                to: "r".into(),
                grantable: false,
            },
            SecurityAction::Grant {
                privileges: vec![],
                object: None,
                to: "r".into(),
                grantable: false,
            },
        ] {
            assert!(matches!(script(&bad), Err(Error::Query(_))), "{bad:?}");
        }
        for unsupported in [
            SecurityAction::SetPassword {
                name: "ana".into(),
                password: "x".into(),
            },
            SecurityAction::CreateUser {
                name: "ana".into(),
                password: Some("x".into()),
            },
            SecurityAction::Grant {
                privileges: vec!["read_data".into()],
                object: None,
                to: "r".into(),
                grantable: true,
            },
        ] {
            assert!(
                matches!(script(&unsupported), Err(Error::Unsupported(_))),
                "{unsupported:?}"
            );
        }
        // A tenant and an alias.
        assert_eq!(
            permission("read_data", Some(&obj(TENANT, "Book/acme")))
                .unwrap()
                .compact(),
            r#"{"action":"read_data","data":{"collection":"Book","tenant":"acme","object":"*"}}"#
        );
        assert_eq!(
            permission("read_aliases", Some(&obj(crate::ALIAS, "Live")))
                .unwrap()
                .compact(),
            r#"{"action":"read_aliases","aliases":{"collection":"*","alias":"Live"}}"#
        );
    }
}
