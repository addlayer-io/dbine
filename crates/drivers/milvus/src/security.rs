//! Users, roles and privileges ("Usuarios y permisos") through the REST
//! API v2: users belong to roles, and roles hold privileges or privilege
//! groups on the whole server, a database (every collection in it) or one
//! collection (`roles/grant_privilege_v2`, with `dbName` and
//! `collectionName`, `*` for all). `root` and the `admin` role can do
//! everything; `public` is every user's.
//!
//! Milvus checks them only with `common.security.authorizationEnabled`;
//! without it, the users and roles still exist and are managed the same.
//! What a connection may do (`Session::permissions`) comes from its user's
//! roles.

use crate::{MilvusSession, PREFIX};
use dbine_driver::{
    Access, Error, Grant, ObjectRef, Permissions, Principal, PrincipalKind, Privilege, Result,
    SecurityAction, SecuritySpec,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The level a privilege is granted at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    /// The whole server (`dbName` and `collectionName` `*`).
    Cluster,
    /// A database (`collectionName` `*`), or all of them.
    Database,
    /// A collection, a database's or all of them.
    Collection,
}

/// Milvus's built-in privilege groups and their level.
pub const GROUPS: &[(&str, Level)] = &[
    ("ClusterReadOnly", Level::Cluster),
    ("ClusterReadWrite", Level::Cluster),
    ("ClusterAdmin", Level::Cluster),
    ("DatabaseReadOnly", Level::Database),
    ("DatabaseReadWrite", Level::Database),
    ("DatabaseAdmin", Level::Database),
    ("CollectionReadOnly", Level::Collection),
    ("CollectionReadWrite", Level::Collection),
    ("CollectionAdmin", Level::Collection),
];

/// The privileges of the server's whole scope (`ClusterAdmin`'s, 2.6 and
/// 3.0).
const CLUSTER: &[&str] = &[
    "ListDatabases",
    "SelectOwnership",
    "SelectUser",
    "DescribeResourceGroup",
    "ListResourceGroups",
    "ListPrivilegeGroups",
    "GetReplicateConfiguration",
    "ListFileResources",
    "FlushAll",
    "TransferNode",
    "TransferReplica",
    "UpdateResourceGroups",
    "AddFileResource",
    "RemoveFileResource",
    "PinSnapshotData",
    "UnpinSnapshotData",
    "BackupRBAC",
    "RestoreRBAC",
    "CreateDatabase",
    "DropDatabase",
    "CreateOwnership",
    "DropOwnership",
    "ManageOwnership",
    "CreateResourceGroup",
    "DropResourceGroup",
    "UpdateUser",
    "CreatePrivilegeGroup",
    "DropPrivilegeGroup",
    "OperatePrivilegeGroup",
    "UpdateReplicateConfiguration",
    "Expr",
    "RestoreExternalSnapshot",
    "ExportSnapshot",
    "ImportBinlog",
];

/// A database's privileges (`DatabaseAdmin`'s; `RenameCollection` is the
/// server's in 2.6).
const DATABASE: &[&str] = &[
    "ShowCollections",
    "DescribeDatabase",
    "AlterDatabase",
    "CreateCollection",
    "DropCollection",
    "RenameCollection",
];

/// A collection's privileges (`CollectionAdmin`'s, 2.6 and 3.0).
const COLLECTION: &[&str] = &[
    "Query",
    "Search",
    "IndexDetail",
    "GetFlushState",
    "GetLoadState",
    "GetLoadingProgress",
    "HasPartition",
    "ShowPartitions",
    "DescribeCollection",
    "DescribeAlias",
    "GetStatistics",
    "ListAliases",
    "GetImportProgress",
    "ListImport",
    "DescribeSnapshot",
    "ListSnapshots",
    "Load",
    "Release",
    "Insert",
    "Delete",
    "Upsert",
    "Import",
    "Flush",
    "Compaction",
    "LoadBalance",
    "CreateIndex",
    "DropIndex",
    "CreatePartition",
    "DropPartition",
    "AddCollectionField",
    "AlterCollectionSchema",
    "RefreshExternalCollection",
    "CreateSnapshot",
    "DropSnapshot",
    "CreateAlias",
    "DropAlias",
    "RestoreSnapshot",
];

/// The level of `privilege` (a privilege or a built-in group); `None`
/// when it's neither (a group of the user's own).
pub fn level(privilege: &str) -> Option<Level> {
    if let Some((_, l)) = GROUPS.iter().find(|(g, _)| *g == privilege) {
        return Some(*l);
    }
    if CLUSTER.contains(&privilege) {
        Some(Level::Cluster)
    } else if DATABASE.contains(&privilege) {
        Some(Level::Database)
    } else if COLLECTION.contains(&privilege) {
        Some(Level::Collection)
    } else {
        None
    }
}

fn kinds(l: Option<Level>) -> &'static [&'static str] {
    match l {
        Some(Level::Cluster) => &[""],
        Some(Level::Database) => &["", "database"],
        Some(Level::Collection) | None => &["", "database", dbine_driver::kinds::COLLECTION],
    }
}

pub fn spec() -> SecuritySpec {
    SecuritySpec {
        privileges: GROUPS
            .iter()
            .map(|(g, _)| *g)
            .chain(CLUSTER.iter().copied())
            .chain(DATABASE.iter().copied())
            .chain(COLLECTION.iter().copied())
            .collect(),
        object_kinds: vec!["", "database", dbine_driver::kinds::COLLECTION],
        create_user: true,
        create_role: true,
        passwords: true,
        membership: true,
        per_database: false,
    }
}

/// What a role can be granted: the server's privilege groups (built-in and
/// its own, from `privilege_groups/list`) and every privilege, each on the
/// scopes its level allows.
pub fn privileges(groups: Option<&J>) -> Vec<Privilege> {
    let mut out: Vec<Privilege> = Vec::new();
    let seen = |name: &str, out: &mut Vec<Privilege>| {
        if !out.iter().any(|p| p.name == name) {
            out.push(Privilege::new(name, kinds(level(name))));
        }
    };
    for g in GROUPS {
        seen(g.0, &mut out);
    }
    for (name, members) in server_groups(groups) {
        seen(&name, &mut out);
        for m in members {
            seen(&m, &mut out);
        }
    }
    for p in CLUSTER.iter().chain(DATABASE).chain(COLLECTION) {
        seen(p, &mut out);
    }
    out
}

/// `privilege_groups/list`'s groups and their privileges (a comma-separated
/// text, or a list).
fn server_groups(list: Option<&J>) -> Vec<(String, Vec<String>)> {
    list.and_then(|l| l.get("privilegeGroups"))
        .and_then(J::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|g| {
            let name = g.get("privilegeGroupName")?.text();
            let members = match g.get("privileges") {
                Some(J::Str(s)) => s
                    .split(',')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .collect(),
                Some(J::Arr(a)) => a
                    .iter()
                    .map(|p| p.get("name").map(J::text).unwrap_or_else(|| p.text()))
                    .collect(),
                _ => Vec::new(),
            };
            Some((name, members))
        })
        .collect()
}

fn request(endpoint: &str, body: Obj) -> String {
    format!("POST {PREFIX}/{endpoint}\n{}", J::Obj(body).pretty())
}

fn s(v: &str) -> J {
    J::Str(v.to_string())
}

/// `dbName` and `collectionName` of a grant: `*` for the whole server;
/// a collection from the explorer (no schema) goes to the tab's database
/// (the console adds it, see `MilvusSession::run_request`).
fn scope(privilege: &str, object: Option<&ObjectRef>) -> Result<Obj> {
    let mut o = Obj::new();
    match object {
        None => {
            o.push(("dbName".into(), s("*")));
            o.push(("collectionName".into(), s("*")));
        }
        Some(obj) => {
            if level(privilege) == Some(Level::Cluster) {
                return Err(Error::Query(format!(
                    "«{privilege}» es un privilegio de todo el servidor: se otorga sobre «todo», no sobre «{}».",
                    obj.name
                )));
            }
            if obj.kind == "database" {
                o.push(("dbName".into(), s(&obj.name)));
                o.push(("collectionName".into(), s("*")));
            } else {
                if level(privilege) == Some(Level::Database) {
                    return Err(Error::Query(format!(
                        "«{privilege}» es un privilegio de una base: se otorga sobre una base o sobre «todo», no sobre la colección «{}».",
                        obj.name
                    )));
                }
                if let Some(db) = obj.schema.as_deref().filter(|d| !d.is_empty()) {
                    o.push(("dbName".into(), s(db)));
                }
                o.push(("collectionName".into(), s(&obj.name)));
            }
        }
    }
    Ok(o)
}

/// The console requests for `action`.
pub fn script(action: &SecurityAction) -> Result<String> {
    Ok(match action {
        SecurityAction::CreateUser { name, password } => {
            let Some(p) = password.as_deref().filter(|p| !p.is_empty()) else {
                return Err(Error::Query(
                    "Milvus pide una contraseña para cada usuario (de 6 a 256 caracteres).".into(),
                ));
            };
            request(
                "users/create",
                vec![("userName".into(), s(name)), ("password".into(), s(p))],
            )
        }
        SecurityAction::CreateRole { name } => {
            request("roles/create", vec![("roleName".into(), s(name))])
        }
        SecurityAction::Drop { name, kind } => match kind {
            PrincipalKind::User => request("users/drop", vec![("userName".into(), s(name))]),
            PrincipalKind::Role => request("roles/drop", vec![("roleName".into(), s(name))]),
        },
        SecurityAction::SetPassword { name, .. } => {
            return Err(Error::Query(format!(
                "Milvus cambia una contraseña solo con la anterior, también para root: corré POST {PREFIX}/users/update_password con {{\"userName\": \"{name}\", \"password\": \"<la actual>\", \"newPassword\": \"<la nueva>\"}}."
            )))
        }
        SecurityAction::SetLogin { .. } => {
            return Err(Error::Query(
                "Milvus no deshabilita usuarios: para que uno no entre, borralo o sacale los roles.".into(),
            ))
        }
        SecurityAction::Grant {
            privileges,
            object,
            to,
            grantable,
        } => {
            let mut out = Vec::new();
            if *grantable {
                out.push(
                    "# Milvus no tiene «con opción de otorgar»: el privilegio se otorga sin ella."
                        .to_string(),
                );
            }
            let mut reqs = Vec::new();
            for p in privileges {
                let mut body: Obj = vec![("roleName".into(), s(to)), ("privilege".into(), s(p))];
                body.extend(scope(p, object.as_ref())?);
                reqs.push(request("roles/grant_privilege_v2", body));
            }
            out.push(reqs.join("\n\n"));
            out.join("\n")
        }
        SecurityAction::Revoke {
            privileges,
            object,
            from,
        } => privileges
            .iter()
            .map(|p| {
                let mut body: Obj =
                    vec![("roleName".into(), s(from)), ("privilege".into(), s(p))];
                body.extend(scope(p, object.as_ref())?);
                Ok(request("roles/revoke_privilege_v2", body))
            })
            .collect::<Result<Vec<_>>>()?
            .join("\n\n"),
        SecurityAction::AddMember { role, member } => request(
            "users/grant_role",
            vec![("userName".into(), s(member)), ("roleName".into(), s(role))],
        ),
        SecurityAction::RemoveMember { role, member } => request(
            "users/revoke_role",
            vec![("userName".into(), s(member)), ("roleName".into(), s(role))],
        ),
    })
}

/// A role's privileges (`roles/describe`'s data) as grants, `via` a role
/// when they're a user's.
pub fn grants_of(describe: &J, via: Option<&str>) -> Vec<Grant> {
    describe
        .as_arr()
        .unwrap_or_default()
        .iter()
        .filter_map(|g| {
            let privilege = g.get("privilege")?.text();
            let db = g.get("dbName").map(J::text).unwrap_or_else(|| "*".into());
            let name = g
                .get("objectName")
                .map(J::text)
                .unwrap_or_else(|| "*".into());
            let (object, object_kind) = match (db.as_str(), name.as_str()) {
                ("*", "*") => (None, None),
                (db, "*") => (Some(db.to_string()), Some("database".to_string())),
                ("*", n) => (
                    Some(n.to_string()),
                    Some(dbine_driver::kinds::COLLECTION.to_string()),
                ),
                (db, n) => (
                    Some(format!("{db}.{n}")),
                    Some(dbine_driver::kinds::COLLECTION.to_string()),
                ),
            };
            Some(Grant {
                privilege,
                object,
                object_kind,
                grantable: false,
                denied: false,
                via: via.map(str::to_string),
            })
        })
        .collect()
}

const BUILT_IN_ROLES: &[&str] = &["admin", "public"];

/// The principals: `users` with their roles, then `roles`.
pub fn principals(
    users: &[(String, Vec<String>)],
    roles: &[String],
    auth: Option<bool>,
) -> Vec<Principal> {
    let details = || {
        match auth {
        Some(true) => vec![("Autorización del servidor".to_string(), "activada".to_string())],
        Some(false) => vec![(
            "Autorización del servidor".to_string(),
            "desactivada (los permisos no se aplican hasta activar common.security.authorizationEnabled)".to_string(),
        )],
        None => Vec::new(),
    }
    };
    let mut out = Vec::new();
    for (name, member_of) in users {
        out.push(Principal {
            name: name.clone(),
            kind: PrincipalKind::User,
            can_login: Some(true),
            superuser: Some(name == "root" || member_of.iter().any(|r| r == "admin")),
            disabled: None,
            member_of: member_of.clone(),
            details: details(),
            system: name == "root",
        });
    }
    for name in roles {
        out.push(Principal {
            name: name.clone(),
            kind: PrincipalKind::Role,
            can_login: None,
            superuser: Some(name == "admin"),
            disabled: None,
            member_of: Vec::new(),
            details: details(),
            system: BUILT_IN_ROLES.contains(&name.as_str()),
        });
    }
    out
}

/// What the connection may do. `user`: its user and that user's roles
/// (`None` with an API key, which can't be told); `granted`: the
/// privileges its roles hold, when they could be read; `auth`: whether it
/// sends credentials at all (without them the server checks nothing);
/// `snapshots`: the server has snapshots (3.0).
pub fn permissions(
    auth: bool,
    user: Option<(&str, &[String])>,
    granted: Option<&[String]>,
    snapshots: bool,
) -> Permissions {
    let everything = |snapshots: bool| Permissions {
        backup: if snapshots {
            Access::Allowed
        } else {
            Access::Unknown
        },
        restore: if snapshots {
            Access::Allowed
        } else {
            Access::Unknown
        },
        profiler: Access::Allowed,
        create_database: Access::Allowed,
        drop_database: Access::Allowed,
        manage_security: Access::Allowed,
        ..Default::default()
    };
    if !auth {
        return everything(snapshots);
    }
    let Some((name, roles)) = user else {
        return Permissions::default();
    };
    if name == "root" || roles.iter().any(|r| r == "admin") {
        return everything(snapshots);
    }
    let Some(granted) = granted else {
        return Permissions::default();
    };
    let has = |p: &str, group: &str| {
        granted
            .iter()
            .any(|g| g == p || g == group || g == "ClusterAdmin")
    };
    let security = [
        "CreateOwnership",
        "DropOwnership",
        "ManageOwnership",
        "UpdateUser",
    ]
    .iter()
    .all(|p| has(p, "ClusterAdmin"));
    let snap = |p: &str| {
        if !snapshots {
            return Access::Unknown;
        }
        Access::check(
            granted
                .iter()
                .any(|g| g == p || g == "CollectionAdmin" || g == "CollectionReadWrite"),
            format!("{p} (o el grupo CollectionReadWrite), o el rol admin (o el usuario root)"),
        )
    };
    Permissions {
        backup: snap("CreateSnapshot"),
        restore: if snapshots {
            Access::check(
                granted.iter().any(|g| g == "RestoreSnapshot" || g == "CollectionAdmin"),
                "RestoreSnapshot (o el grupo CollectionAdmin), o el rol admin (o el usuario root)",
            )
        } else {
            Access::Unknown
        },
        create_database: Access::check(has("CreateDatabase", "ClusterAdmin"), "CreateDatabase, o el rol admin (o el usuario root)"),
        drop_database: Access::check(has("DropDatabase", "ClusterAdmin"), "DropDatabase, o el rol admin (o el usuario root)"),
        manage_security: Access::check(security, "CreateOwnership, DropOwnership, ManageOwnership y UpdateUser (el grupo ClusterAdmin), o el rol admin (o el usuario root)"),
        ..Default::default()
    }
}

impl MilvusSession {
    async fn names_of(&self, endpoint: &str, body: Obj) -> Result<Vec<String>> {
        self.names(endpoint, &J::Obj(body)).await
    }

    async fn roles_of(&self, user: &str) -> Result<Vec<String>> {
        self.names_of("users/describe", vec![("userName".into(), s(user))])
            .await
    }

    async fn role_grants(&self, role: &str) -> Result<J> {
        self.data(
            "roles/describe",
            &J::Obj(vec![("roleName".into(), s(role))]),
        )
        .await
    }

    pub(crate) async fn principal_list(&self) -> Result<Vec<Principal>> {
        let users = self.names_of("users/list", Vec::new()).await?;
        let mut with_roles = Vec::new();
        for u in users {
            let roles = self.roles_of(&u).await.unwrap_or_default();
            with_roles.push((u, roles));
        }
        let roles = self.names_of("roles/list", Vec::new()).await?;
        Ok(principals(&with_roles, &roles, Some(self.authenticated)))
    }

    pub(crate) async fn grant_list(&self, principal: &str) -> Result<Vec<Grant>> {
        let roles = self.names_of("roles/list", Vec::new()).await?;
        if roles.iter().any(|r| r == principal) {
            return Ok(grants_of(&self.role_grants(principal).await?, None));
        }
        let mut out = Vec::new();
        for r in self.roles_of(principal).await? {
            out.extend(grants_of(&self.role_grants(&r).await?, Some(&r)));
        }
        Ok(out)
    }

    pub(crate) async fn privilege_list(&self) -> Result<Vec<Privilege>> {
        let groups = self
            .data("privilege_groups/list", &J::Obj(Vec::new()))
            .await
            .ok();
        Ok(privileges(groups.as_ref()))
    }

    pub(crate) async fn connection_permissions(&self) -> Result<Permissions> {
        let snapshots = self.major.is_some_and(|m| m >= 3);
        if !self.authenticated {
            return Ok(permissions(false, None, None, snapshots));
        }
        let Some(user) = self.user.clone() else {
            return Ok(permissions(true, None, None, snapshots));
        };
        let roles = self.roles_of(&user).await.unwrap_or_default();
        let mut granted: Option<Vec<String>> = Some(Vec::new());
        for r in &roles {
            match self.role_grants(r).await {
                Ok(d) => {
                    if let Some(g) = granted.as_mut() {
                        g.extend(grants_of(&d, None).into_iter().map(|x| x.privilege));
                    }
                }
                // A user without SelectOwnership doesn't see its roles'
                // privileges.
                Err(_) => granted = None,
            }
        }
        Ok(permissions(
            true,
            Some((&user, &roles)),
            granted.as_deref(),
            snapshots,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(kind: &str, schema: Option<&str>, name: &str) -> ObjectRef {
        ObjectRef {
            kind: kind.into(),
            schema: schema.map(str::to_string),
            name: name.into(),
        }
    }

    fn bodies(script: &str) -> Vec<String> {
        script
            .split("\n\n")
            .map(|b| {
                let b = b.trim_start_matches(|c| c != 'P');
                let (l, body) = b.split_once('\n').unwrap();
                format!("{l} {}", J::parse(body).unwrap().compact())
            })
            .collect()
    }

    #[test]
    fn levels() {
        assert_eq!(level("CreateDatabase"), Some(Level::Cluster));
        assert_eq!(level("ClusterReadOnly"), Some(Level::Cluster));
        assert_eq!(level("ShowCollections"), Some(Level::Database));
        assert_eq!(level("Search"), Some(Level::Collection));
        assert_eq!(level("CollectionAdmin"), Some(Level::Collection));
        assert_eq!(level("mi_grupo"), None);
    }

    #[test]
    fn scripts_for_every_action() {
        let one = |a: SecurityAction| bodies(&script(&a).unwrap());
        assert_eq!(
            one(SecurityAction::CreateUser {
                name: "ana".into(),
                password: Some("Secreto123".into())
            }),
            [r#"POST /v2/vectordb/users/create {"userName":"ana","password":"Secreto123"}"#]
        );
        assert!(script(&SecurityAction::CreateUser {
            name: "ana".into(),
            password: None
        })
        .is_err());
        assert_eq!(
            one(SecurityAction::Drop {
                name: "lectores".into(),
                kind: PrincipalKind::Role
            }),
            [r#"POST /v2/vectordb/roles/drop {"roleName":"lectores"}"#]
        );
        assert_eq!(
            one(SecurityAction::AddMember {
                role: "lectores".into(),
                member: "ana".into()
            }),
            [r#"POST /v2/vectordb/users/grant_role {"userName":"ana","roleName":"lectores"}"#]
        );
        // The whole server, a database, a collection of the tab's database
        // and one of another.
        assert_eq!(
            one(SecurityAction::Grant {
                privileges: vec!["ClusterReadOnly".into(), "Search".into()],
                object: None,
                to: "r".into(),
                grantable: false
            }),
            [
                r#"POST /v2/vectordb/roles/grant_privilege_v2 {"roleName":"r","privilege":"ClusterReadOnly","dbName":"*","collectionName":"*"}"#,
                r#"POST /v2/vectordb/roles/grant_privilege_v2 {"roleName":"r","privilege":"Search","dbName":"*","collectionName":"*"}"#
            ]
        );
        assert_eq!(
            one(SecurityAction::Grant {
                privileges: vec!["DatabaseReadOnly".into()],
                object: Some(obj("database", None, "ventas")),
                to: "r".into(),
                grantable: false
            }),
            [
                r#"POST /v2/vectordb/roles/grant_privilege_v2 {"roleName":"r","privilege":"DatabaseReadOnly","dbName":"ventas","collectionName":"*"}"#
            ]
        );
        assert_eq!(
            one(SecurityAction::Grant {
                privileges: vec!["Query".into()],
                object: Some(obj("collection", None, "docs")),
                to: "r".into(),
                grantable: true
            }),
            [
                r#"POST /v2/vectordb/roles/grant_privilege_v2 {"roleName":"r","privilege":"Query","collectionName":"docs"}"#
            ]
        );
        assert!(script(&SecurityAction::Grant {
            privileges: vec!["Query".into()],
            object: None,
            to: "r".into(),
            grantable: true
        })
        .unwrap()
        .starts_with("# Milvus no tiene"));
        assert_eq!(
            one(SecurityAction::Revoke {
                privileges: vec!["Query".into()],
                object: Some(obj("collection", Some("ventas"), "docs")),
                from: "r".into(),
            }),
            [
                r#"POST /v2/vectordb/roles/revoke_privilege_v2 {"roleName":"r","privilege":"Query","dbName":"ventas","collectionName":"docs"}"#
            ]
        );
        // A privilege on a scope it doesn't have.
        let e = script(&SecurityAction::Grant {
            privileges: vec!["CreateDatabase".into()],
            object: Some(obj("database", None, "ventas")),
            to: "r".into(),
            grantable: false,
        })
        .unwrap_err()
        .to_string();
        assert!(e.contains("todo el servidor"), "{e}");
        assert!(script(&SecurityAction::Grant {
            privileges: vec!["CreateCollection".into()],
            object: Some(obj("collection", None, "docs")),
            to: "r".into(),
            grantable: false,
        })
        .is_err());
        // What Milvus can't do says why.
        let e = script(&SecurityAction::SetPassword {
            name: "ana".into(),
            password: "x".into(),
        })
        .unwrap_err()
        .to_string();
        assert!(e.contains("users/update_password"), "{e}");
        assert!(script(&SecurityAction::SetLogin {
            name: "ana".into(),
            enabled: false
        })
        .is_err());
    }

    #[test]
    fn grants_read_back_as_the_ui_revokes_them() {
        let d = J::parse(r#"[{"dbName":"*","objectName":"*","objectType":"Global","privilege":"CreateDatabase"},
            {"dbName":"default","objectName":"*","objectType":"Global","privilege":"DatabaseReadOnly"},
            {"dbName":"default","objectName":"docs","objectType":"Collection","privilege":"Query"}]"#).unwrap();
        let g = grants_of(&d, Some("lectores"));
        assert_eq!(g.len(), 3);
        assert_eq!(
            (g[0].object.as_deref(), g[0].object_kind.as_deref()),
            (None, None)
        );
        assert_eq!(
            (g[1].object.as_deref(), g[1].object_kind.as_deref()),
            (Some("default"), Some("database"))
        );
        assert_eq!(
            (g[2].object.as_deref(), g[2].object_kind.as_deref()),
            (Some("default.docs"), Some("collection"))
        );
        assert_eq!(g[2].via.as_deref(), Some("lectores"));
    }

    #[test]
    fn principals_and_privileges() {
        let p = principals(
            &[
                ("root".into(), vec![]),
                ("ana".into(), vec!["admin".into()]),
                ("bob".into(), vec!["public".into()]),
            ],
            &["admin".into(), "public".into(), "lectores".into()],
            Some(true),
        );
        assert!(p[0].system && p[0].superuser == Some(true));
        assert_eq!(p[1].superuser, Some(true));
        assert_eq!(p[2].superuser, Some(false));
        assert!(p[3].system && p[4].system && !p[5].system);
        assert_eq!(p[5].kind, PrincipalKind::Role);
        let groups = J::parse(r#"{"privilegeGroups":[{"privilegeGroupName":"ClusterReadOnly","privileges":"ListDatabases,SelectUser"},{"privilegeGroupName":"mio","privileges":"Query,Nuevo"}]}"#).unwrap();
        let list = privileges(Some(&groups));
        let on = |n: &str| {
            list.iter()
                .find(|p| p.name == n)
                .map(|p| p.on.clone())
                .unwrap()
        };
        assert_eq!(on("ClusterReadOnly"), [""]);
        assert_eq!(on("DatabaseAdmin"), ["", "database"]);
        assert_eq!(on("Search"), ["", "database", "collection"]);
        // The server's own groups and privileges this driver doesn't know.
        assert_eq!(on("mio"), ["", "database", "collection"]);
        assert!(list.iter().any(|p| p.name == "Nuevo"));
        assert_eq!(list.iter().filter(|p| p.name == "Query").count(), 1);
    }

    #[test]
    fn what_the_connection_may_do() {
        // No credentials: the server checks nothing.
        let p = permissions(false, None, None, false);
        assert_eq!(p.create_database, Access::Allowed);
        assert_eq!(p.backup, Access::Unknown);
        assert_eq!(permissions(false, None, None, true).backup, Access::Allowed);
        // An API key: can't be told.
        assert_eq!(permissions(true, None, None, true), Permissions::default());
        // root and admins.
        assert_eq!(
            permissions(true, Some(("root", &[])), None, false).manage_security,
            Access::Allowed
        );
        let admin = vec!["admin".to_string()];
        assert_eq!(
            permissions(true, Some(("ana", &admin)), None, false).drop_database,
            Access::Allowed
        );
        // Someone else: by its roles' privileges, when they're readable.
        let roles = vec!["r".to_string()];
        assert_eq!(
            permissions(true, Some(("bob", &roles)), None, true),
            Permissions::default()
        );
        let granted = vec![
            "CreateDatabase".to_string(),
            "CollectionReadWrite".to_string(),
        ];
        let p = permissions(true, Some(("bob", &roles)), Some(&granted), true);
        assert_eq!(p.create_database, Access::Allowed);
        assert!(p.drop_database.is_denied() && p.manage_security.is_denied());
        assert_eq!(p.backup, Access::Allowed);
        assert!(p.restore.is_denied());
    }
}
