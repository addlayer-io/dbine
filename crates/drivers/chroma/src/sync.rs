//! Schema sync: the requests that turn one collection into another.
//!
//! - **Create** and **drop**: the collection's `POST` (see [`crate::ddl`])
//!   and its `DELETE`, its records with a list first (see
//!   [`crate::drop_guard`]).
//! - **Alter**, with `PUT /collections/<c>`, what Chroma changes in place:
//!   the collection's metadata (`new_metadata`, whole), the embedding
//!   function, and the index parameters it allows (HNSW's `ef_search`,
//!   `max_neighbors`, `num_threads`, `resize_factor`, `sync_threshold`,
//!   `batch_size`; SPANN's `ef_search` and `search_nprobe`).
//! - **Warnings** for what needs the collection made again and its records
//!   copied: the space, the algorithm, `ef_construction` and the rest of the
//!   index, the embeddings' size, a key's index (Chroma sets the schema when
//!   it makes the collection). Chroma can't leave a collection without
//!   metadata either. Metadata keys need no request: Chroma declares none.

use crate::collection::sorted;
use crate::ddl::{
    dense_of, index_settings, is_sparse_type, json_opt, table_ddl, HNSW_UPDATABLE, OWN_COLUMNS,
    SPANN_UPDATABLE,
};
use crate::paths::seg;
use dbine_driver::{DdlParts, Result, SyncScript, TableChange, TableSchema};
use dbine_driver_elasticsearch::json::{Obj, J};

/// The requests that apply `changes`, in order, and what they can't do.
pub fn sync_script(changes: &[TableChange]) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    for ch in changes {
        match ch {
            TableChange::Create { table } => out.statements.push(table_ddl(
                table,
                DdlParts {
                    drop: false,
                    if_exists: false,
                    create: true,
                    indexes: true,
                    foreign_keys: false,
                },
            )?),
            TableChange::Drop { table } => out
                .statements
                .push(crate::drop_guard::request(table.name.trim())),
            TableChange::Alter { old, new } => alter(old, new, &mut out)?,
        }
    }
    Ok(out)
}

/// The dense vector column of a collection (Chroma's embedding).
fn dense_column(t: &TableSchema) -> Option<&dbine_driver::ColumnDef> {
    t.columns.iter().find(|c| dense_of(&c.data_type).is_some())
}

/// Whether a column turns its key's inverted index off.
fn index_off(c: &dbine_driver::ColumnDef) -> bool {
    c.options.get("inverted_index").map(|v| v.trim()) == Some("false")
}

fn alter(old: &TableSchema, new: &TableSchema, out: &mut SyncScript) -> Result<()> {
    let name = new.name.trim();
    let mut remake: Vec<String> = Vec::new();
    let mut body: Obj = Vec::new();
    let mut config: Obj = Vec::new();

    // The collection's metadata, whole.
    let meta = |t: &TableSchema| {
        json_opt(&t.options, "metadata")
            .map(|m| m.filter(|m| !m.is_empty()).map(|m| sorted(&J::Obj(m))))
    };
    match (meta(old)?, meta(new)?) {
        (a, Some(b)) if a.as_ref() != Some(&b) => body.push(("new_metadata".into(), b)),
        (Some(_), None) => remake.push(
            "sus metadatos no quedan vacíos (Chroma no deja una colección sin metadatos)".into(),
        ),
        _ => {}
    }

    // The embedding function the clients use.
    let ef = |t: &TableSchema| {
        json_opt(&t.options, "embedding_function").map(|e| e.map(|e| sorted(&J::Obj(e))))
    };
    match (ef(old)?, ef(new)?) {
        (a, Some(b)) if a.as_ref() != Some(&b) => config.push(("embedding_function".into(), b)),
        (Some(_), None) => remake.push("la función de embedding no se quita".into()),
        _ => {}
    }

    // The embedding: its size and its index.
    let (oc, nc) = (dense_column(old), dense_column(new));
    let dims =
        |c: Option<&dbine_driver::ColumnDef>| c.and_then(|c| dense_of(&c.data_type)).flatten();
    if let (Some(a), Some(b)) = (dims(oc), dims(nc)) {
        if a != b {
            remake.push(format!(
                "el tamaño de los embeddings ({a} → {b}), que Chroma fija con el primero que se escribe"
            ));
        }
    }
    let col = |c: Option<&dbine_driver::ColumnDef>| {
        c.map(|c| c.name.trim().to_string())
            .unwrap_or_else(|| "embedding".into())
    };
    let (oa, os) = index_settings(old, &col(oc), &mut Vec::new())?;
    let (na, ns) = index_settings(new, &col(nc), &mut Vec::new())?;
    let get = |s: &Obj, k: &str| s.iter().find(|(n, _)| n == k).map(|(_, v)| v.compact());
    if oa != na {
        remake.push(format!(
            "el algoritmo del índice ({} → {})",
            oa.to_ascii_uppercase(),
            na.to_ascii_uppercase()
        ));
    } else {
        let updatable = if na == "hnsw" {
            HNSW_UPDATABLE
        } else {
            SPANN_UPDATABLE
        };
        let mut changed: Obj = Vec::new();
        for (k, v) in &ns {
            let before = get(&os, k);
            if before.as_deref() == Some(v.compact().as_str()) {
                continue;
            }
            if k == "space" {
                remake.push(format!(
                    "la distancia ({} → {})",
                    before.unwrap_or_else(|| "l2".into()).trim_matches('"'),
                    v.text()
                ));
            } else if before.is_none() && !updatable.contains(&k.as_str()) {
                // A setting the new side names and the old one leaves to
                // Chroma: it may be the same value; only a known one counts.
                remake.push(format!("«{k}» del índice"));
            } else if updatable.contains(&k.as_str()) {
                changed.push((k.clone(), v.clone()));
            } else {
                remake.push(format!(
                    "«{k}» del índice ({} → {})",
                    before.unwrap_or_default(),
                    v.compact()
                ));
            }
        }
        if !changed.is_empty() {
            config.push((na.clone(), J::Obj(changed)));
        }
    }

    // A key's index: Chroma sets it when it makes the collection.
    let mut keys: Vec<String> = Vec::new();
    for c in new.columns.iter().filter(|c| {
        let n = c.name.trim();
        !OWN_COLUMNS.contains(&n) && dense_of(&c.data_type).is_none()
    }) {
        let before = old.columns.iter().find(|o| o.name.trim() == c.name.trim());
        let sparse = is_sparse_type(&c.data_type);
        let changed = match before {
            Some(o) => is_sparse_type(&o.data_type) != sparse || index_off(o) != index_off(c),
            None => sparse || index_off(c),
        };
        if changed {
            keys.push(c.name.trim().to_string());
        }
    }
    if !keys.is_empty() {
        remake.push(format!("el índice de {}", keys.join(", ")));
    }

    if !config.is_empty() {
        body.push(("new_configuration".into(), J::Obj(config)));
    }
    if !body.is_empty() {
        out.statements.push(format!(
            "PUT /collections/{}\n{}",
            seg(name),
            J::Obj(body).pretty()
        ));
    }
    if !remake.is_empty() {
        out.warnings.push(format!(
            "«{name}»: Chroma no cambia en una colección ya creada {}. Hay que crearla de nuevo y copiar sus registros.",
            remake.join("; ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddl::tests::{col, vix};
    use dbine_driver_elasticsearch::console::{self, Command};

    fn table(
        name: &str,
        columns: Vec<dbine_driver::ColumnDef>,
        indexes: Vec<dbine_driver::IndexDef>,
    ) -> TableSchema {
        TableSchema {
            kind: "collection".into(),
            name: name.into(),
            columns,
            indexes,
            ..Default::default()
        }
    }

    fn base(metric: &str, params: &[(&str, &str)]) -> TableSchema {
        table(
            "docs",
            vec![
                col("id", "string", &[]),
                col("document", "string", &[]),
                col("title", "string", &[]),
                col("embedding", "vector(3)", &[]),
            ],
            vec![vix("embedding", "hnsw", metric, params)],
        )
    }

    fn requests(statements: &[String]) -> Vec<(String, String, J)> {
        statements
            .iter()
            .flat_map(|s| console::parse(s).unwrap())
            .map(|c| match c {
                Command::Http(r) => (
                    r.method,
                    r.path,
                    r.body.map(|b| J::parse(&b).unwrap()).unwrap_or(J::Null),
                ),
                Command::Sql(s) => panic!("{s}"),
            })
            .collect()
    }

    #[test]
    fn create_and_drop() {
        let t = base("cosine", &[]);
        let s = sync_script(&[
            TableChange::Create { table: t.clone() },
            TableChange::Drop {
                table: table("old", vec![], vec![]),
            },
        ])
        .unwrap();
        let reqs = requests(&s.statements);
        assert_eq!(reqs[0].0, "POST");
        assert_eq!(reqs[0].1, "/collections");
        assert_eq!(reqs[0].2.get("name").and_then(J::as_str), Some("docs"));
        assert_eq!(reqs[1].0, "DELETE");
        assert_eq!(reqs[1].1, "/collections/old?dbine_records_first=true");
    }

    #[test]
    fn what_chroma_changes_in_place_is_one_put() {
        let mut old = base("cosine", &[("m", "16"), ("ef_search", "100")]);
        old.options.insert("metadata".into(), r#"{"a":1}"#.into());
        let mut new = base("cosine", &[("m", "32"), ("ef_search", "50")]);
        new.options
            .insert("metadata".into(), r#"{"a":2,"b":"x"}"#.into());
        // A metadata key more: nothing to do for it.
        new.columns.push(col("extra", "integer", &[]));
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        let reqs = requests(&s.statements);
        assert_eq!(reqs.len(), 1);
        let (m, p, body) = &reqs[0];
        assert_eq!((m.as_str(), p.as_str()), ("PUT", "/collections/docs"));
        assert_eq!(
            body.get("new_metadata").unwrap().compact(),
            r#"{"a":2,"b":"x"}"#
        );
        assert_eq!(
            body.at(&["new_configuration", "hnsw"]).unwrap().compact(),
            r#"{"ef_search":50,"max_neighbors":32}"#
        );
        // Nothing changed: nothing to run.
        let same = base("cosine", &[]);
        let s = sync_script(&[TableChange::Alter {
            old: same.clone(),
            new: same,
        }])
        .unwrap();
        assert!(s.statements.is_empty() && s.warnings.is_empty());
    }

    #[test]
    fn what_needs_the_collection_made_again_is_a_warning() {
        let old = base("cosine", &[("ef_construction", "100")]);
        for new in [
            base("l2", &[("ef_construction", "100")]),
            base("cosine", &[("ef_construction", "200")]),
            table(
                "docs",
                vec![col("embedding", "vector(3)", &[])],
                vec![vix("embedding", "spann", "cosine", &[])],
            ),
            table(
                "docs",
                vec![col("embedding", "vector(4)", &[])],
                vec![vix(
                    "embedding",
                    "hnsw",
                    "cosine",
                    &[("ef_construction", "100")],
                )],
            ),
            {
                let mut t = base("cosine", &[("ef_construction", "100")]);
                t.columns[2]
                    .options
                    .insert("inverted_index".into(), "false".into());
                t
            },
            {
                let mut t = base("cosine", &[("ef_construction", "100")]);
                t.columns.push(col("bm25", "sparse_vector", &[]));
                t
            },
        ] {
            let s = sync_script(&[TableChange::Alter {
                old: old.clone(),
                new: new.clone(),
            }])
            .unwrap();
            assert_eq!(s.warnings.len(), 1, "{new:?}: {:?}", s.warnings);
            assert!(s.warnings[0].contains("«docs»"), "{:?}", s.warnings);
            assert!(s.statements.is_empty(), "{:?}", s.statements);
        }
        // Metadata can't go to none.
        let mut with = base("cosine", &[]);
        with.options.insert("metadata".into(), r#"{"a":1}"#.into());
        let s = sync_script(&[TableChange::Alter {
            old: with,
            new: base("cosine", &[]),
        }])
        .unwrap();
        assert_eq!(s.warnings.len(), 1);
        assert!(s.warnings[0].contains("metadatos"), "{:?}", s.warnings);
    }
}
