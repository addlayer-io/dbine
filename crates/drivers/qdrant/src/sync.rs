//! Schema sync ("Comparar esquemas") for collections, in console syntax.
//!
//! What Qdrant changes in place goes in one `PATCH /collections/<c>`: a
//! vector's storage (`on_disk`), HNSW and quantization, a sparse vector's
//! modifier and index, the collection's replication, write consistency,
//! read fan-out and payload storage, and its HNSW, optimizers,
//! quantization and strict mode. Payload indexes are created and dropped
//! (a changed one is dropped and made again: the points don't change).
//!
//! What it can't change in place is left as it is, with a warning, never
//! by dropping data: adding or removing a vector (dense or sparse), a
//! vector's size, distance, element type or multivector setting, the
//! unnamed vector becoming a named one, the shards, the sharding method and
//! the WAL. Those need the collection made again and its points loaded
//! back (a migration does that).

use crate::collection::seg;
use crate::ddl::{check_name, collection_hnsw, index_request, plan, table_ddl, Plan};
use dbine_driver::{DdlParts, Result, SyncScript, TableChange, TableSchema};
use dbine_driver_elasticsearch::json::{Obj, J};

pub fn sync_script(changes: &[TableChange]) -> Result<SyncScript> {
    let (mut drops, mut alters, mut creates, mut warnings) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for ch in changes {
        match ch {
            TableChange::Create { table } => creates.push(table_ddl(
                table,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )?),
            TableChange::Drop { table } => {
                warnings.push(format!(
                    "Se borra la colección {} con todos sus puntos.",
                    table.name
                ));
                drops.push(table_ddl(
                    table,
                    DdlParts {
                        drop: true,
                        ..Default::default()
                    },
                )?);
            }
            TableChange::Alter { old, new } => alter(old, new, &mut alters, &mut warnings)?,
        }
    }
    Ok(SyncScript {
        statements: [drops, alters, creates].concat(),
        warnings,
    })
}

fn get<'a>(o: &'a Obj, key: &str) -> Option<&'a J> {
    o.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// `j` with every object's keys sorted, to compare.
fn canonical(j: &J) -> J {
    match j {
        J::Obj(o) => {
            let mut o: Obj = o.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
            o.sort_by(|a, b| a.0.cmp(&b.0));
            J::Obj(o)
        }
        J::Arr(a) => J::Arr(a.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

fn same(a: Option<&J>, b: Option<&J>) -> bool {
    a.map(canonical) == b.map(canonical)
}

/// Every key `new` gives has the value it has in `old` (what a `PATCH`,
/// which merges, would leave as it is).
fn covered(old: Option<&J>, new: &J) -> bool {
    match (old, new) {
        (Some(J::Obj(o)), J::Obj(n)) => n.iter().all(|(k, v)| covered(get(o, k), v)),
        (Some(o), n) => canonical(o) == canonical(n),
        (None, _) => false,
    }
}

/// The dense vectors of a plan, by name (`""`: the unnamed one).
fn dense_of(p: &Plan) -> Vec<(String, Obj)> {
    match get(&p.body, "vectors") {
        Some(J::Obj(v)) if get(v, "size").is_some() => vec![(String::new(), v.clone())],
        Some(J::Obj(named)) => named
            .iter()
            .filter_map(|(n, v)| v.as_obj().map(|o| (n.clone(), o.clone())))
            .collect(),
        _ => Vec::new(),
    }
}

fn sparse_of(p: &Plan) -> Obj {
    match get(&p.body, "sparse_vectors") {
        Some(J::Obj(o)) => o.clone(),
        _ => Obj::new(),
    }
}

/// A vector's HNSW as it ends up: its own over the collection's `m` and
/// `ef_construct`.
fn effective_hnsw(v: &Obj, collection: (u64, u64)) -> J {
    let mut h: Obj = vec![
        ("m".into(), J::Num(collection.0.into())),
        ("ef_construct".into(), J::Num(collection.1.into())),
    ];
    if let Some(J::Obj(own)) = get(v, "hnsw_config") {
        for (k, x) in own {
            match h.iter_mut().find(|(n, _)| n == k) {
                Some(slot) => slot.1 = x.clone(),
                None => h.push((k.clone(), x.clone())),
            }
        }
    }
    J::Obj(h)
}

fn shown(name: &str) -> &str {
    if name.is_empty() {
        "vector"
    } else {
        name
    }
}

/// Payload index schemas compared as one: `"keyword"` is `{"type": "keyword"}`.
fn index_schema(j: &J) -> J {
    match j {
        J::Obj(o) if o.len() == 1 && get(o, "type").is_some() => {
            get(o, "type").cloned().unwrap_or(J::Null)
        }
        other => canonical(other),
    }
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let name = new.name.trim();
    check_name(name)?;
    let path = format!("/collections/{}", seg(name));
    let (op, np) = (plan(old)?, plan(new)?);
    let (oh, nh) = (collection_hnsw(old)?, collection_hnsw(new)?);
    let recreate = |what: String| {
        format!("{name}: {what} Hay que crear la colección de nuevo y volver a cargar sus puntos; se deja como está.")
    };
    let mut patch = Obj::new();

    // Dense vectors.
    let (od, nd) = (dense_of(&op), dense_of(&np));
    let unnamed = |d: &[(String, Obj)]| d.len() == 1 && d[0].0.is_empty();
    if !od.is_empty() && !nd.is_empty() && unnamed(&od) != unnamed(&nd) {
        warnings.push(recreate(
            "el vector sin nombre no pasa a tener nombre (ni al revés) en una colección existente."
                .into(),
        ));
    } else {
        let mut vectors = Obj::new();
        for (n, nv) in &nd {
            let Some((_, ov)) = od.iter().find(|(o, _)| o == n) else {
                warnings.push(recreate(format!(
                    "Qdrant no agrega vectores a una colección que ya existe («{}»).",
                    shown(n)
                )));
                continue;
            };
            let fixed = ["size", "distance", "datatype", "multivector_config"];
            if fixed.iter().any(|k| !same(get(ov, k), get(nv, k))) {
                warnings.push(recreate(format!(
                    "el tamaño, la distancia, el tipo o los vectores por punto de «{}» no cambian en una colección existente.",
                    shown(n)
                )));
                continue;
            }
            let mut diff = Obj::new();
            let on_disk = |v: &Obj| get(v, "on_disk").and_then(J::as_bool).unwrap_or(false);
            if on_disk(ov) != on_disk(nv) {
                diff.push(("on_disk".into(), J::Bool(on_disk(nv))));
            }
            let (oe, ne) = (effective_hnsw(ov, oh), effective_hnsw(nv, nh));
            if !same(Some(&oe), Some(&ne)) {
                diff.push(("hnsw_config".into(), ne));
            }
            match (
                get(ov, "quantization_config"),
                get(nv, "quantization_config"),
            ) {
                (a, b) if same(a, b) => {}
                (_, Some(q)) => diff.push(("quantization_config".into(), q.clone())),
                (Some(_), None) => {
                    diff.push(("quantization_config".into(), J::Str("Disabled".into())))
                }
                (None, None) => {}
            }
            if !diff.is_empty() {
                vectors.push((n.clone(), J::Obj(diff)));
            }
        }
        for (n, _) in od.iter().filter(|(o, _)| !nd.iter().any(|(n, _)| n == o)) {
            warnings.push(recreate(format!(
                "Qdrant no quita vectores de una colección que ya existe («{}»).",
                shown(n)
            )));
        }
        if !vectors.is_empty() {
            patch.push(("vectors".into(), J::Obj(vectors)));
        }
    }

    // Sparse vectors.
    let (os, ns) = (sparse_of(&op), sparse_of(&np));
    let mut sparse = Obj::new();
    for (n, nv) in &ns {
        let Some(ov) = get(&os, n) else {
            warnings.push(recreate(format!(
                "Qdrant no agrega vectores dispersos a una colección que ya existe («{n}»)."
            )));
            continue;
        };
        let mut diff = Obj::new();
        let modifier = |v: &J| {
            v.get("modifier")
                .and_then(J::as_str)
                .filter(|m| !m.is_empty())
                .unwrap_or("none")
                .to_string()
        };
        if modifier(ov) != modifier(nv) {
            diff.push(("modifier".into(), J::Str(modifier(nv))));
        }
        if let Some(ni) = nv.get("index") {
            if !covered(ov.get("index"), ni) {
                diff.push(("index".into(), ni.clone()));
            }
        }
        if !diff.is_empty() {
            sparse.push((n.clone(), J::Obj(diff)));
        }
    }
    for (n, _) in os.iter().filter(|(o, _)| get(&ns, o).is_none()) {
        warnings.push(recreate(format!(
            "Qdrant no quita vectores dispersos de una colección que ya existe («{n}»)."
        )));
    }
    if !sparse.is_empty() {
        patch.push(("sparse_vectors".into(), J::Obj(sparse)));
    }

    // The collection's settings.
    for k in ["shard_number", "sharding_method"] {
        if let Some(v) = get(&np.body, k) {
            if !same(get(&op.body, k), Some(v)) {
                warnings.push(recreate(format!("«{k}» se fija al crear la colección.")));
            }
        }
    }
    let mut params = Obj::new();
    for k in [
        "replication_factor",
        "write_consistency_factor",
        "read_fan_out_factor",
        "on_disk_payload",
    ] {
        if let Some(v) = get(&np.body, k) {
            if !same(get(&op.body, k), Some(v)) {
                params.push((k.to_string(), v.clone()));
            }
        }
    }
    if !params.is_empty() {
        patch.push(("params".into(), J::Obj(params)));
    }
    for k in ["hnsw_config", "optimizers_config", "strict_mode_config"] {
        if let Some(v) = get(&np.body, k) {
            if !covered(get(&op.body, k), v) {
                patch.push((k.to_string(), v.clone()));
            }
        }
    }
    match (
        get(&op.body, "quantization_config"),
        get(&np.body, "quantization_config"),
    ) {
        (a, b) if same(a, b) => {}
        (_, Some(q)) => patch.push(("quantization_config".into(), q.clone())),
        (Some(_), None) => patch.push(("quantization_config".into(), J::Str("Disabled".into()))),
        (None, None) => {}
    }
    if let Some(w) = get(&np.body, "wal_config") {
        if !covered(get(&op.body, "wal_config"), w) {
            warnings.push(recreate("el WAL se fija al crear la colección.".into()));
        }
    }
    if !patch.is_empty() {
        out.push(format!("PATCH {path}\n{}", J::Obj(patch).pretty()));
    }

    // Payload indexes, by field.
    for (field, os, _) in &op.indexes {
        match np.indexes.iter().find(|(f, _, _)| f == field) {
            Some((_, ns, _)) if index_schema(os) == index_schema(ns) => {}
            Some(_) => {
                warnings.push(format!(
                    "{name}: el índice de payload de «{field}» cambia: se borra y se crea de nuevo (los puntos no cambian; mientras se construye, los filtros sobre ese campo son más lentos)."
                ));
                out.push(format!("DELETE {path}/index/{}?wait=true", seg(field)));
            }
            None => out.push(format!("DELETE {path}/index/{}?wait=true", seg(field))),
        }
    }
    for (field, ns, _) in &np.indexes {
        let unchanged = op
            .indexes
            .iter()
            .any(|(f, os, _)| f == field && index_schema(os) == index_schema(ns));
        if !unchanged {
            out.push(index_request(&path, field, ns));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, IndexDef, VectorIndex};

    fn col(name: &str, ty: &str, opts: &[(&str, &str)]) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn vix(col: &str, metric: &str, params: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: col.into(),
            columns: vec![col.into()],
            vector: Some(VectorIndex {
                algorithm: Some("hnsw".into()),
                metric: Some(metric.into()),
                params: params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }),
            ..Default::default()
        }
    }

    fn pix(col: &str, kind: &str) -> IndexDef {
        IndexDef {
            name: col.into(),
            columns: vec![col.into()],
            kind: Some(kind.into()),
            ..Default::default()
        }
    }

    fn table(
        columns: Vec<ColumnDef>,
        indexes: Vec<IndexDef>,
        opts: &[(&str, &str)],
    ) -> TableSchema {
        TableSchema {
            kind: "collection".into(),
            name: "docs".into(),
            columns,
            indexes,
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn base() -> TableSchema {
        table(
            vec![
                col("text", "vector(4)", &[]),
                col("image", "vector(3)", &[]),
                col("bm25", "sparse_vector", &[]),
                col("title", "keyword", &[]),
            ],
            vec![
                vix("text", "cosine", &[("m", "16"), ("ef_construction", "100")]),
                vix("image", "ip", &[]),
                pix("title", "keyword"),
                pix("price", "float"),
            ],
            &[
                ("replication_factor", "1"),
                (
                    "hnsw_config",
                    r#"{"m":16,"ef_construct":100,"full_scan_threshold":10000}"#,
                ),
                (
                    "optimizers_config",
                    r#"{"indexing_threshold":10000,"deleted_threshold":0.2}"#,
                ),
                ("wal_config", r#"{"wal_capacity_mb":32}"#),
            ],
        )
    }

    fn alter_of(old: TableSchema, new: TableSchema) -> SyncScript {
        sync_script(&[TableChange::Alter { old, new }]).unwrap()
    }

    #[test]
    fn nothing_changed_nothing_to_do() {
        let s = alter_of(base(), base());
        assert!(s.statements.is_empty(), "{:?}", s.statements);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    }

    #[test]
    fn what_changes_in_place_is_one_patch_and_the_index_requests() {
        let mut new = base();
        // A vector's storage, HNSW and quantization; a sparse vector's modifier.
        new.columns[0]
            .options
            .insert("on_disk".into(), "true".into());
        new.indexes[0] = vix("text", "cosine", &[("m", "32"), ("quantization", "int8")]);
        new.columns[2]
            .options
            .insert("modifier".into(), "idf".into());
        // The collection's settings.
        new.options.insert("replication_factor".into(), "2".into());
        new.options.insert(
            "optimizers_config".into(),
            r#"{"indexing_threshold":20000}"#.into(),
        );
        new.options
            .insert("quantization_config".into(), r#"{"binary":{}}"#.into());
        // Payload indexes: one changed, one dropped, one new.
        new.indexes[2] = pix("title", "text");
        new.indexes.remove(3);
        new.indexes.push(pix("when", "datetime"));
        let s = alter_of(base(), new);
        let heads: Vec<&str> = s
            .statements
            .iter()
            .map(|x| x.lines().next().unwrap())
            .collect();
        assert_eq!(
            heads,
            [
                "PATCH /collections/docs",
                "DELETE /collections/docs/index/title?wait=true",
                "DELETE /collections/docs/index/price?wait=true",
                "PUT /collections/docs/index?wait=true",
                "PUT /collections/docs/index?wait=true",
            ]
        );
        let patch = J::parse(s.statements[0].split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            patch.get("vectors").unwrap().compact(),
            r#"{"text":{"on_disk":true,"hnsw_config":{"m":32,"ef_construct":100},"quantization_config":{"scalar":{"type":"int8"}}}}"#
        );
        assert_eq!(
            patch.get("sparse_vectors").unwrap().compact(),
            r#"{"bm25":{"modifier":"idf"}}"#
        );
        assert_eq!(
            patch.get("params").unwrap().compact(),
            r#"{"replication_factor":2}"#
        );
        assert_eq!(
            patch.get("optimizers_config").unwrap().compact(),
            r#"{"indexing_threshold":20000}"#
        );
        assert_eq!(
            patch.get("quantization_config").unwrap().compact(),
            r#"{"binary":{}}"#
        );
        // The shared keys only: an unchanged HNSW isn't patched.
        assert!(patch.get("hnsw_config").is_none());
        assert!(
            s.statements[3].contains(r#""field_name": "title""#),
            "{:?}",
            s.statements
        );
        assert!(s.statements[3].contains(r#""field_schema": "text""#));
        assert!(s.statements[4].contains(r#""field_name": "when""#));
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
        assert!(s.warnings[0].contains("«title»"), "{:?}", s.warnings);
    }

    #[test]
    fn quantization_and_vector_hnsw_go_back_to_none_and_the_collection_s() {
        let mut old = base();
        old.indexes[0] = vix("text", "cosine", &[("m", "32"), ("quantization", "int8")]);
        old.options.insert(
            "quantization_config".into(),
            r#"{"scalar":{"type":"int8"}}"#.into(),
        );
        let s = alter_of(old, base());
        let patch = J::parse(s.statements[0].split_once('\n').unwrap().1).unwrap();
        assert_eq!(
            patch.get("vectors").unwrap().compact(),
            r#"{"text":{"hnsw_config":{"m":16,"ef_construct":100},"quantization_config":"Disabled"}}"#
        );
        assert_eq!(
            patch.get("quantization_config").and_then(J::as_str),
            Some("Disabled")
        );
    }

    #[test]
    fn what_needs_the_collection_made_again_only_warns() {
        let mut new = base();
        // A vector's size and distance, a new vector, a removed one.
        new.columns[0].data_type = "vector(8)".into();
        new.indexes[1] = vix("image", "l2", &[]);
        new.columns.push(col("extra", "vector(2)", &[]));
        new.columns.retain(|c| c.name != "bm25");
        new.columns.push(col("splade", "sparse_vector", &[]));
        new.options.insert("shard_number".into(), "3".into());
        new.options
            .insert("wal_config".into(), r#"{"wal_capacity_mb":64}"#.into());
        let s = alter_of(base(), new);
        assert!(s.statements.is_empty(), "{:?}", s.statements);
        let w = s.warnings.join("\n");
        for needle in [
            "«text»",
            "«image»",
            "«extra»",
            "«bm25»",
            "«splade»",
            "shard_number",
            "WAL",
        ] {
            assert!(w.contains(needle), "{needle}: {w}");
        }
        assert!(
            s.warnings.iter().all(|w| w.contains("se deja como está")),
            "{w}"
        );
        // The unnamed vector can't become a named one.
        let unnamed = table(vec![col("vector", "vector(2)", &[])], vec![], &[]);
        let named = table(vec![col("v", "vector(2)", &[])], vec![], &[]);
        let s = alter_of(unnamed, named);
        assert!(s.statements.is_empty());
        assert_eq!(s.warnings.len(), 1, "{:?}", s.warnings);
    }

    #[test]
    fn create_and_drop() {
        let s = sync_script(&[
            TableChange::Drop { table: base() },
            TableChange::Create { table: base() },
        ])
        .unwrap();
        assert!(s.statements[0].starts_with("DELETE /collections/docs"));
        assert!(s.statements[1].contains("PUT /collections/docs\n"));
        assert!(s.statements[1].contains("/index?wait=true"));
        assert!(s.warnings[0].contains("todos sus puntos"));
    }
}
