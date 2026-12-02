//! Schema sync ("Comparar esquemas") for indexes, in console syntax.
//!
//! What Pinecone changes in place goes in one `PATCH /indexes/<name>`: the
//! deletion protection, the tags (a removed one is set to `""`), a pod's
//! replicas and pod type, the read capacity of a serverless or BYOC index,
//! and the hosted embedding model's field map and parameters (or one added
//! to an index without a model).
//!
//! What it can't change in place is left as it is, with a warning, never
//! by dropping data: the dimension, the metric, dense or sparse, where it
//! runs (serverless, pod, BYOC; the cloud, region or environment), a pod's
//! pods and shards, the metadata fields indexed for filtering, and the
//! model of an index that has one. Those need the index made again and its
//! records loaded back (a migration does that).

use crate::ddl::{check_name, plan, table_ddl, Plan};
use crate::index::seg;
use dbine_driver::{DdlParts, Result, SyncScript, TableChange, TableSchema};
use dbine_driver_elasticsearch::json::{Obj, J};

/// What a schema sync can't change on an index that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fixed {
    Dimension,
    Metric,
    VectorType,
    Deployment,
    CloudOrRegion,
    Environment,
    PodsAndShards,
    Filterable,
    Model,
    ModelRemoved,
    /// A document index's declared fields.
    Fields,
    /// Where a document index runs.
    DocumentDeployment,
}

/// The warning for what stays as it is, a whole sentence per case.
pub fn recreate(name: &str, what: Fixed) -> String {
    match what {
        Fixed::Dimension => format!("{name}: la dimensión no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::Metric => format!("{name}: la métrica no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::VectorType => format!("{name}: el tipo de vector (denso o disperso) no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::Deployment => format!("{name}: un índice que ya existe no cambia de despliegue (serverless, pod o BYOC); hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::CloudOrRegion => format!("{name}: la nube y la región no cambian en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::Environment => format!("{name}: el entorno no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::PodsAndShards => format!("{name}: la cantidad de pods y de shards no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::Filterable => format!("{name}: los campos de la metadata indexados para filtrar no cambian en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::Model => format!("{name}: el modelo de embeddings no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::ModelRemoved => format!("{name}: a un índice que ya existe no se le quita el modelo de embeddings; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::DocumentDeployment => format!("{name}: un índice que ya existe no cambia de despliegue (serverless o BYOC); hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
        Fixed::Fields => format!("{name}: los campos declarados del esquema no cambian en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."),
    }
}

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
                    "Se borra el índice {} con todos sus registros, en todos sus namespaces.",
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

/// The plan's `spec`: where it runs and its settings.
fn spec_of(p: &Plan) -> (String, Obj) {
    match get(&p.body, "spec")
        .and_then(J::as_obj)
        .and_then(|s| s.first())
    {
        Some((k, J::Obj(o))) => (k.clone(), o.clone()),
        _ => ("serverless".into(), Obj::new()),
    }
}

fn integrated(p: &Plan) -> bool {
    p.path.ends_with("create-for-model")
}

fn alter(
    old: &TableSchema,
    new: &TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let name = new.name.trim();
    check_name(name)?;
    if crate::documents::is_table(old) || crate::documents::is_table(new) {
        return crate::documents::alter(old, new, out, warnings);
    }
    let (op, np) = (plan(old)?, plan(new)?);
    let recreate = |what: Fixed| recreate(name, what);
    let mut patch = Obj::new();
    let (oi, ni) = (integrated(&op), integrated(&np));
    // Where the settings are: the spec of an index, the body of one made
    // for a model.
    let (ok, os) = if oi {
        ("serverless".to_string(), op.body.clone())
    } else {
        spec_of(&op)
    };
    let (nk, ns) = if ni {
        ("serverless".to_string(), np.body.clone())
    } else {
        spec_of(&np)
    };
    if !oi && !ni {
        for (k, what) in [
            ("dimension", Fixed::Dimension),
            ("metric", Fixed::Metric),
            ("vector_type", Fixed::VectorType),
        ] {
            if !same(get(&op.body, k), get(&np.body, k)) {
                warnings.push(recreate(what));
            }
        }
    }
    if ok != nk {
        warnings.push(recreate(Fixed::Deployment));
    } else {
        if !same(get(&os, "cloud"), get(&ns, "cloud"))
            || !same(get(&os, "region"), get(&ns, "region"))
        {
            warnings.push(recreate(Fixed::CloudOrRegion));
        }
        if !same(get(&os, "environment"), get(&ns, "environment")) {
            warnings.push(recreate(Fixed::Environment));
        }
        if !same(get(&os, "pods"), get(&ns, "pods"))
            || !same(get(&os, "shards"), get(&ns, "shards"))
        {
            warnings.push(recreate(Fixed::PodsAndShards));
        }
        if !same(get(&os, "schema"), get(&ns, "schema"))
            || !same(get(&os, "metadata_config"), get(&ns, "metadata_config"))
        {
            warnings.push(recreate(Fixed::Filterable));
        }
        let mut spec = Obj::new();
        if nk == "pod" {
            for k in ["replicas", "pod_type"] {
                if let Some(v) = get(&ns, k) {
                    if !same(get(&os, k), Some(v)) {
                        spec.push((k.to_string(), v.clone()));
                    }
                }
            }
        } else if !same(get(&os, "read_capacity"), get(&ns, "read_capacity")) {
            let rc = get(&ns, "read_capacity")
                .cloned()
                .unwrap_or_else(|| J::Obj(vec![("mode".into(), J::Str("OnDemand".into()))]));
            spec.push(("read_capacity".into(), rc));
        }
        if !spec.is_empty() {
            patch.push(("spec".into(), J::Obj(vec![(nk.clone(), J::Obj(spec))])));
        }
    }
    // The hosted embedding model.
    let (oe, ne) = (get(&op.body, "embed"), get(&np.body, "embed"));
    match (oe, ne) {
        (Some(o), Some(n)) if !same(Some(o), Some(n)) => {
            if !same(o.get("model"), n.get("model")) {
                warnings.push(recreate(Fixed::Model));
            }
            let mut e = Obj::new();
            for k in ["field_map", "read_parameters", "write_parameters"] {
                if let Some(v) = n.get(k).filter(|v| !same(o.get(k), Some(v))) {
                    e.push((k.to_string(), v.clone()));
                }
            }
            if !e.is_empty() {
                patch.push(("embed".into(), J::Obj(e)));
            }
        }
        (None, Some(n)) => {
            // An index without a model takes one whose dimension and metric
            // are its own.
            let e: Obj = n
                .as_obj()
                .map(|o| {
                    o.iter()
                        .filter(|(k, _)| {
                            matches!(
                                k.as_str(),
                                "model" | "field_map" | "read_parameters" | "write_parameters"
                            )
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            patch.push(("embed".into(), J::Obj(e)));
        }
        (Some(_), None) => warnings.push(recreate(Fixed::ModelRemoved)),
        _ => {}
    }
    if let Some(dp) = get(&np.body, "deletion_protection") {
        if !same(get(&op.body, "deletion_protection"), Some(dp)) {
            patch.push(("deletion_protection".into(), dp.clone()));
        }
    }
    let (ot, nt) = (get(&op.body, "tags"), get(&np.body, "tags"));
    if !same(ot, nt) {
        let mut tags: Obj = nt.and_then(J::as_obj).cloned().unwrap_or_default();
        for (k, _) in ot
            .and_then(J::as_obj)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            if !tags.iter().any(|(n, _)| n == k) {
                // Pinecone unsets a tag given as "".
                tags.push((k.clone(), J::Str(String::new())));
            }
        }
        patch.push(("tags".into(), J::Obj(tags)));
    }
    if !patch.is_empty() {
        out.push(format!(
            "PATCH /indexes/{}\n{}",
            seg(name),
            J::Obj(patch).pretty()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, IndexDef, VectorIndex};

    fn table(
        name: &str,
        dims: u32,
        metric: &str,
        options: &[(&str, &str)],
        filterable: &[&str],
    ) -> TableSchema {
        let mut indexes = vec![IndexDef {
            name: "values".into(),
            columns: vec!["values".into()],
            vector: Some(VectorIndex {
                algorithm: None,
                metric: Some(metric.into()),
                params: Default::default(),
            }),
            ..Default::default()
        }];
        indexes.extend(filterable.iter().map(|f| IndexDef {
            name: f.to_string(),
            columns: vec![f.to_string()],
            ..Default::default()
        }));
        TableSchema {
            kind: "collection".into(),
            name: name.into(),
            columns: vec![ColumnDef {
                name: "values".into(),
                data_type: format!("vector({dims})"),
                ..Default::default()
            }],
            indexes,
            options: options
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn patch_of(s: &SyncScript) -> J {
        assert_eq!(s.statements.len(), 1, "{:?}", s.statements);
        let (head, body) = s.statements[0].split_once('\n').unwrap();
        assert_eq!(head, "PATCH /indexes/movies");
        J::parse(body).unwrap()
    }

    #[test]
    fn what_changes_in_place_goes_in_one_patch() {
        let old = table(
            "movies",
            3,
            "cosine",
            &[
                ("deletion_protection", "disabled"),
                ("tags", r#"{"a":"1","b":"2"}"#),
            ],
            &[],
        );
        let new = table(
            "movies",
            3,
            "cosine",
            &[
                ("deletion_protection", "enabled"),
                ("tags", r#"{"a":"9","c":"3"}"#),
            ],
            &[],
        );
        let s = sync_script(&[TableChange::Alter { old, new }]).unwrap();
        assert_eq!(
            patch_of(&s).compact(),
            r#"{"deletion_protection":"enabled","tags":{"a":"9","c":"3","b":""}}"#
        );
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        // A pod's replicas and type; dedicated read nodes.
        let pod = |r: &str, t: &str| {
            table(
                "movies",
                3,
                "cosine",
                &[
                    ("spec", "pod"),
                    ("environment", "e"),
                    ("replicas", r),
                    ("pod_type", t),
                ],
                &[],
            )
        };
        let s = sync_script(&[TableChange::Alter {
            old: pod("1", "p1.x1"),
            new: pod("2", "p1.x2"),
        }])
        .unwrap();
        assert_eq!(
            patch_of(&s).compact(),
            r#"{"spec":{"pod":{"replicas":2,"pod_type":"p1.x2"}}}"#
        );
        let rc = r#"{"mode":"Dedicated","dedicated":{"node_type":"b1","scaling":"Manual","manual":{"replicas":2,"shards":1}}}"#;
        let s = sync_script(&[TableChange::Alter {
            old: table("movies", 3, "cosine", &[], &[]),
            new: table("movies", 3, "cosine", &[("read_capacity", rc)], &[]),
        }])
        .unwrap();
        assert_eq!(
            patch_of(&s)
                .at(&["spec", "serverless", "read_capacity", "mode"])
                .and_then(J::as_str),
            Some("Dedicated")
        );
        // Back to on demand.
        let s = sync_script(&[TableChange::Alter {
            old: table("movies", 3, "cosine", &[("read_capacity", rc)], &[]),
            new: table("movies", 3, "cosine", &[], &[]),
        }])
        .unwrap();
        assert_eq!(
            patch_of(&s).compact(),
            r#"{"spec":{"serverless":{"read_capacity":{"mode":"OnDemand"}}}}"#
        );
        // The same: nothing to do.
        let same = table(
            "movies",
            3,
            "cosine",
            &[("tags", r#"{"a":"1"}"#)],
            &["genre"],
        );
        let s = sync_script(&[TableChange::Alter {
            old: same.clone(),
            new: same,
        }])
        .unwrap();
        assert!(s.statements.is_empty() && s.warnings.is_empty(), "{s:?}");
    }

    #[test]
    fn the_rest_is_left_with_a_warning() {
        let old = table("movies", 3, "cosine", &[], &[]);
        for (new, what) in [
            (table("movies", 8, "cosine", &[], &[]), "dimensión"),
            (table("movies", 3, "ip", &[], &[]), "métrica"),
            (
                table("movies", 3, "cosine", &[("region", "eu-west-1")], &[]),
                "región",
            ),
            (
                table(
                    "movies",
                    3,
                    "cosine",
                    &[("spec", "pod"), ("environment", "e")],
                    &[],
                ),
                "serverless",
            ),
            (table("movies", 3, "cosine", &[], &["genre"]), "filtrar"),
        ] {
            let s = sync_script(&[TableChange::Alter {
                old: old.clone(),
                new,
            }])
            .unwrap();
            assert!(s.statements.is_empty(), "{what}: {:?}", s.statements);
            assert!(
                s.warnings
                    .iter()
                    .any(|w| w.contains(what) && w.starts_with("movies:")),
                "{what}: {:?}",
                s.warnings
            );
        }
        // An index made and one dropped.
        let s = sync_script(&[
            TableChange::Create {
                table: table("movies", 3, "cosine", &[], &[]),
            },
            TableChange::Drop {
                table: table("old-one", 3, "cosine", &[], &[]),
            },
        ])
        .unwrap();
        assert_eq!(s.statements.len(), 2);
        assert_eq!(s.statements[0], "DELETE /indexes/old-one");
        assert!(s.statements[1].starts_with("POST /indexes\n"));
        assert!(s.warnings.iter().any(|w| w.contains("old-one")));
    }

    #[test]
    fn each_thing_left_as_it_is_is_a_whole_sentence() {
        assert_eq!(
            recreate("movies", Fixed::PodsAndShards),
            "movies: la cantidad de pods y de shards no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está."
        );
        assert!(recreate("movies", Fixed::Filterable).contains("no cambian"));
        assert!(recreate("docs", Fixed::DocumentDeployment).contains("(serverless o BYOC)"));
    }
}
