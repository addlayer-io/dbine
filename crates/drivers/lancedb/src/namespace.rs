//! LanceDB namespaces as the explorer's databases. The root of the folder
//! (or bucket, or LanceDB Cloud database) is «default»; each namespace below
//! it is a database named by its path, its levels joined by `/` (`sales`,
//! `sales/eu`), which LanceDB doesn't allow inside a name. A session works
//! in one namespace: it lists, opens, makes and drops only its tables.
//!
//! In a local folder LanceDB keeps its namespaces in a `__manifest` table
//! (the directory namespace's catalog); the root's tables stay as
//! `<name>.lance` directories. A namespace is dropped empty, so "Borrar"
//! drops its tables and the namespaces below it first.

use crate::query::lance_err;
use crate::LanceSession;
use dbine_driver::{Error, Result};
use futures::TryStreamExt;
use lance_namespace::models::{
    CreateNamespaceRequest, DescribeNamespaceRequest, DropNamespaceRequest,
};

/// The root's name.
pub const ROOT: &str = "default";
/// Between the levels of a namespace's path.
pub const SEP: char = '/';
/// LanceDB's limits: levels of a path, characters of a level.
const MAX_LEVELS: usize = 10;
const MAX_CHARS: usize = 128;
/// Namespaces the explorer lists, at most.
pub const MAX_LISTED: usize = 1000;

/// The namespace path of a database name (`None`, "" or «default»: the
/// root), each level checked as LanceDB checks it.
pub fn path_of(database: Option<&str>) -> Result<Vec<String>> {
    let Some(name) = database
        .map(str::trim)
        .filter(|d| !d.is_empty() && *d != ROOT)
    else {
        return Ok(Vec::new());
    };
    let levels: Vec<String> = name.split(SEP).map(|l| l.trim().to_string()).collect();
    if levels.len() > MAX_LEVELS {
        return Err(Error::Query(format!(
            "«{name}» tiene más de {MAX_LEVELS} niveles: LanceDB no anida tanto los namespaces."
        )));
    }
    for l in &levels {
        let ok = !l.is_empty()
            && l != "."
            && l != ".."
            && l.len() <= MAX_CHARS
            && l.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !ok {
            return Err(Error::Query(format!(
                "«{name}» no es un namespace válido: LanceDB acepta letras y números sin acentos, «-», «_» y «.» (hasta {MAX_CHARS} por nivel), con los niveles separados por «/»."
            )));
        }
    }
    Ok(levels)
}

/// The database name of a namespace path.
pub fn name_of(path: &[String]) -> String {
    if path.is_empty() {
        ROOT.to_string()
    } else {
        path.join(&SEP.to_string())
    }
}

fn not_found(path: &[String]) -> Error {
    Error::Query(format!("No existe el namespace «{}».", name_of(path)))
}

/// The namespaces right below `parent`.
async fn children(db: &lancedb::Connection, parent: &[String]) -> Result<Vec<Vec<String>>> {
    let names: Vec<String> = db
        .list_namespaces(parent, Default::default())
        .try_collect()
        .await
        .map_err(lance_err)?;
    Ok(names
        .into_iter()
        .map(|n| {
            let mut p = parent.to_vec();
            p.push(n);
            p
        })
        .collect())
}

/// Whether the namespace `path` exists (the root always does).
pub async fn exists(db: &lancedb::Connection, path: &[String]) -> Result<bool> {
    if path.is_empty() {
        return Ok(true);
    }
    let mut req = DescribeNamespaceRequest::new();
    req.id = Some(path.to_vec());
    match db.describe_namespace(req).await {
        Ok(_) => Ok(true),
        Err(e) => {
            let text = e.to_string().to_ascii_lowercase();
            if text.contains("not found") || text.contains("not exist") {
                Ok(false)
            } else {
                Err(lance_err(e))
            }
        }
    }
}

impl LanceSession {
    /// «default» and every namespace below it, by path, at most
    /// [`MAX_LISTED`]. A connection whose catalog keeps no namespaces
    /// answers the root only.
    pub(crate) async fn namespace_names(&self) -> Result<Vec<String>> {
        let mut out = vec![ROOT.to_string()];
        let mut found: Vec<Vec<String>> = Vec::new();
        let mut queue: Vec<Vec<String>> = match children(&self.db, &[]).await {
            Ok(c) => c,
            Err(_) => return Ok(out),
        };
        while let Some(p) = queue.pop() {
            if found.len() >= MAX_LISTED {
                break;
            }
            if p.len() < MAX_LEVELS {
                if let Ok(more) = children(&self.db, &p).await {
                    queue.extend(more);
                }
            }
            found.push(p);
        }
        let mut names: Vec<String> = found.iter().map(|p| name_of(p)).collect();
        names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b)));
        out.extend(names);
        Ok(out)
    }

    pub(crate) async fn create_namespace(&self, name: &str) -> Result<()> {
        self.refuse_on_read_only("Conexión de solo lectura: no se puede crear un namespace.")?;
        let path = path_of(Some(name))?;
        if path.is_empty() {
            return Err(Error::Query(format!(
                "«{ROOT}» es la raíz de la conexión: ya existe."
            )));
        }
        let parent = &path[..path.len() - 1];
        if !exists(&self.db, parent).await? {
            return Err(not_found(parent));
        }
        if exists(&self.db, &path).await? {
            return Err(Error::Query(format!(
                "Ya existe el namespace «{}».",
                name_of(&path)
            )));
        }
        let mut req = CreateNamespaceRequest::new();
        req.id = Some(path);
        req.mode = Some("Create".into());
        self.db.create_namespace(req).await.map_err(lance_err)?;
        Ok(())
    }

    /// Drops the namespace's tables and the namespaces below it, deepest
    /// first, then the namespace.
    pub(crate) async fn drop_namespace(&self, name: &str) -> Result<()> {
        let path = path_of(Some(name))?;
        if path.is_empty() {
            return Err(Error::Unsupported(format!(
                "«{ROOT}» es la raíz de la conexión (la carpeta, el bucket o la base de LanceDB Cloud): no se borra desde DBine. Sus tablas se borran con DROP TABLE."
            )));
        }
        self.refuse_on_read_only("Conexión de solo lectura: no se puede borrar un namespace.")?;
        if !exists(&self.db, &path).await? {
            return Err(not_found(&path));
        }
        let mut all = vec![path.clone()];
        let mut i = 0;
        while i < all.len() {
            let below = children(&self.db, &all[i]).await?;
            all.extend(below);
            i += 1;
        }
        all.sort_by_key(|p| std::cmp::Reverse(p.len()));
        for p in all {
            self.db.drop_all_tables(&p).await.map_err(lance_err)?;
            let mut req = DropNamespaceRequest::new();
            req.id = Some(p);
            self.db.drop_namespace(req).await.map_err(lance_err)?;
        }
        Ok(())
    }

    /// `refusal` is the whole sentence, so each one is translated as is.
    fn refuse_on_read_only(&self, refusal: &str) -> Result<()> {
        if self.read_only {
            return Err(Error::Query(refusal.to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_names_and_paths() {
        assert!(path_of(None).unwrap().is_empty());
        assert!(path_of(Some("")).unwrap().is_empty());
        assert!(path_of(Some("default")).unwrap().is_empty());
        assert_eq!(path_of(Some("sales")).unwrap(), ["sales"]);
        assert_eq!(path_of(Some("sales/eu.v2")).unwrap(), ["sales", "eu.v2"]);
        for bad in ["a b", "a//b", "a/", "ñandú", "x$y", "..", "a/./b"] {
            assert!(path_of(Some(bad)).is_err(), "{bad}");
        }
        let deep = ["a"; 11].join("/");
        assert!(path_of(Some(&deep)).is_err());
        assert_eq!(name_of(&[]), "default");
        assert_eq!(name_of(&["sales".into(), "eu".into()]), "sales/eu");
    }
}
