//! The label designer ("Nueva etiqueta de nodos") and the scripts built
//! from a [`TableSchema`], as native requests.
//!
//! HelixDB has no schema to create: a label exists while an element has
//! it, and its properties are whatever its elements hold. What a label
//! declares are its indexes, so a label as a `TableSchema` is (the same
//! both ways: what `schema` reads is what this writes):
//!
//! - **Columns.** `$id` (and `$from`, `$to` on an edge label), never
//!   created; the properties, which HelixDB doesn't declare (the script
//!   lists them in a comment); and the vectors, `vector(768)`.
//! - **Vector indexes** ([`IndexDef::vector`]): HNSW with HelixDB's fixed
//!   settings, on one vector property, with its distance: `cosine`, `l2`
//!   (Euclidean) or `l1` (Manhattan). A vector property without one gets a
//!   Euclidean index (it supposes nothing about the vectors' length), and
//!   the script says so: without an index HelixDB keeps the numbers as a
//!   plain list and can't search them.
//! - **Other indexes**, on one property each, their family in `kind`:
//!   `equality` (the default; `unique` on node labels only), `range` (its
//!   `direction` option, `asc` or `desc`) and `text` (BM25). Vector and
//!   text indexes take a `tenant_property` option.

use crate::catalog::{Index, IndexKind, Metric};
use crate::native::{self, obj, Entity};
use dbine_driver::vector::metric;
use dbine_driver::{
    CreateTemplate, DdlParts, DesignerSpec, Error, IndexDef, Result, TableSchema, VectorIndexSpec,
};
use dbine_driver_elasticsearch::json::J;

/// The vector type of a column (`vector(768)`): its dimension.
pub fn vector_dims(data_type: &str) -> Option<u32> {
    let t = data_type.trim().to_ascii_lowercase();
    let inner = t.strip_prefix("vector")?.trim().strip_prefix('(')?;
    inner.strip_suffix(')')?.trim().parse().ok()
}

pub fn designer() -> DesignerSpec {
    DesignerSpec {
        kind: crate::LABEL,
        label: "Nueva etiqueta de nodos",
        data_types: vec![
            "vector(768)",
            "string",
            "integer",
            "float",
            "boolean",
            "date_time",
            "array",
            "object",
        ],
        schemas: false,
        // Every element has its `$id`: no column makes it.
        primary_key: false,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: vec![],
        table_options: vec![],
        columns_required: false,
        vector_indexes: Some(VectorIndexSpec {
            algorithms: vec!["hnsw"],
            metrics: vec![metric::L2, metric::COSINE, metric::L1],
            // HelixDB fixes m (16) and ef_construction (200).
            params: vec![],
            filter_columns: false,
        }),
    }
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![
        CreateTemplate {
            kind: crate::LABEL,
            label: "Nueva etiqueta de nodos (script)",
            template: r#"// Un nodo con un vector, y el índice vectorial que lo busca.
POST /v2/query
{"request_type": "write", "query": {"write": {"entries": [
  {"query": {"name": "node", "root": {"add_n": {"label": "{name}", "properties": [["title", {"value": {"string": "Hola"}}], ["embedding", {"value": {"f32_array": [0.1, 0.2, 0.3]}}]]}}}}
], "returns": ["node"]}}}

POST /v2/query
{"request_type": "write", "query": {"write": {"entries": [
  {"query": {"name": "index", "root": {"create_index": {"spec": {"node_vector": {"label": "{name}", "property": "embedding", "dimension": 3, "metric": "cosine"}}, "if_not_exists": true}}}}
], "returns": ["index"]}}}"#
                .into(),
        },
        CreateTemplate {
            kind: crate::EDGE,
            label: "Nueva etiqueta de aristas (script)",
            template: r#"// Una arista del nodo 0 al nodo 1: cambiá los ids por los de tus nodos.
POST /v2/query
{"request_type": "write", "query": {"write": {"entries": [
  {"query": {"name": "edge", "root": {"add_e": {"input": {"nodes": {"reference": {"ids": [0]}}}, "label": "{name}", "to": {"ids": [1]}, "properties": [["since", {"value": {"i64": 2026}}]]}}}}
], "returns": ["edge"]}}}"#
                .into(),
        },
    ]
}

/// A comment of the console: each line of `text` on its own `// ` line,
/// whatever ends it (`\n`, `\r\n`, `\r`, or Unicode's line separators,
/// which an editor may take as line ends too).
pub fn comment(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace(['\r', '\u{85}', '\u{2028}', '\u{2029}'], "\n")
        .lines()
        .map(|l| format!("// {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A name as a comment shows it: its control characters (a line break, a
/// tab…) and Unicode's line separators escaped (`\n`), so a name from the
/// database stays on its line.
pub fn shown(name: &str) -> std::borrow::Cow<'_, str> {
    let odd = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if !name.contains(odd) {
        return name.into();
    }
    name.chars()
        .map(|c| {
            if odd(c) {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect::<String>()
        .into()
}

/// A vector index's distance: DBine's standard name as HelixDB's. `None`
/// when HelixDB has no such distance.
fn metric_of(index: &IndexDef) -> Option<Metric> {
    match index
        .vector
        .as_ref()
        .and_then(|v| v.metric.as_deref())
        .map(|m| m.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") => Some(Metric::Euclidean),
        Some(metric::COSINE) => Some(Metric::Cosine),
        Some(metric::L2) | Some("euclidean") => Some(Metric::Euclidean),
        Some(metric::L1) | Some("manhattan") => Some(Metric::Manhattan),
        Some(_) => None,
    }
}

/// A table's indexes as HelixDB's, with what changed on the way (Spanish,
/// for the script's comments).
pub fn indexes_of(t: &TableSchema) -> Result<(Vec<Index>, Vec<String>)> {
    let entity = Entity::of_kind(&t.kind);
    let mut out: Vec<Index> = Vec::new();
    let mut notes = Vec::new();
    let column_type = |c: &str| {
        t.columns
            .iter()
            .find(|x| x.name == c)
            .map(|x| x.data_type.as_str())
            .unwrap_or("")
    };
    for idx in &t.indexes {
        let [column] = idx.columns.as_slice() else {
            notes.push(format!(
                "HelixDB indexa una sola propiedad por índice: el índice {} queda afuera.",
                idx.name
            ));
            continue;
        };
        if column.starts_with('$') {
            notes.push(format!(
                "El índice {} es sobre {column}, que HelixDB numera solo: queda afuera.",
                idx.name
            ));
            continue;
        }
        let tenant = idx
            .options
            .get("tenant_property")
            .cloned()
            .filter(|t| !t.is_empty());
        let kind = if let Some(v) = &idx.vector {
            let dims = vector_dims(column_type(column))
                .or_else(|| idx.options.get("dimension").and_then(|d| d.parse().ok()))
                .ok_or_else(|| {
                    Error::Query(format!(
                        "El índice vectorial {} necesita la dimensión de su columna {column}, por ejemplo vector(768).",
                        idx.name
                    ))
                })?;
            let metric = match metric_of(idx) {
                Some(m) => m,
                None => {
                    notes.push(format!(
                        "HelixDB no tiene la distancia {} del índice {}: el vector {column} queda con un índice euclidiano (l2).",
                        v.metric.as_deref().unwrap_or(""),
                        idx.name
                    ));
                    Metric::Euclidean
                }
            };
            if let Some(a) = v
                .algorithm
                .as_deref()
                .filter(|a| !a.eq_ignore_ascii_case("hnsw"))
            {
                notes.push(format!(
                    "HelixDB indexa los vectores con HNSW: el índice {} ({a}) se crea como HNSW.",
                    idx.name
                ));
            }
            let fixed = [
                (dbine_driver::vector::param::M, crate::catalog::HNSW_M),
                (
                    dbine_driver::vector::param::EF_CONSTRUCTION,
                    crate::catalog::HNSW_EF_CONSTRUCTION,
                ),
            ];
            if v.params.iter().any(|(k, val)| {
                !val.trim().is_empty()
                    && fixed
                        .iter()
                        .find(|(name, _)| name == k)
                        .is_none_or(|(_, f)| f != &val.trim())
            }) {
                notes.push(format!(
                    "HelixDB fija m en 16 y ef_construction en 200: los parámetros del índice {} no se usan.",
                    idx.name
                ));
            }
            IndexKind::Vector {
                dims,
                metric: Some(metric),
                tenant,
            }
        } else {
            match idx.kind.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("range") => IndexKind::Range {
                    descending: idx
                        .options
                        .get("direction")
                        .is_some_and(|d| d.eq_ignore_ascii_case("desc")),
                },
                Some("text") => IndexKind::Text { tenant },
                _ => {
                    let unique = idx.unique && entity == Entity::Node;
                    if idx.unique && entity == Entity::Edge {
                        notes.push(format!(
                            "HelixDB no tiene índices únicos en las aristas: el índice {} se crea sin unicidad.",
                            idx.name
                        ));
                    }
                    IndexKind::Equality { unique }
                }
            }
        };
        let index = Index {
            entity,
            label: t.name.clone(),
            property: column.clone(),
            kind,
        };
        if !out.iter().any(|i| same_slot(i, &index)) {
            out.push(index);
        }
    }
    // A vector property without an index: a Euclidean one.
    for c in &t.columns {
        let Some(dims) = vector_dims(&c.data_type) else {
            continue;
        };
        let indexed = out
            .iter()
            .any(|i| i.property == c.name && matches!(i.kind, IndexKind::Vector { .. }));
        if !indexed {
            notes.push(format!(
                "El vector {} no tenía índice: se crea uno euclidiano (l2), porque sin índice HelixDB guarda los números como una lista y no puede buscarlos.",
                c.name
            ));
            out.push(Index {
                entity,
                label: t.name.clone(),
                property: c.name.clone(),
                kind: IndexKind::Vector {
                    dims,
                    metric: Some(Metric::Euclidean),
                    tenant: None,
                },
            });
        }
    }
    Ok((out, notes))
}

/// HelixDB keeps one index of each family per label and property.
pub fn same_slot(a: &Index, b: &Index) -> bool {
    a.entity == b.entity
        && a.label == b.label
        && a.property == b.property
        && family(&a.kind) == family(&b.kind)
}

fn family(k: &IndexKind) -> u8 {
    match k {
        IndexKind::Equality { .. } => 0,
        IndexKind::Range { .. } => 1,
        IndexKind::Vector { .. } => 2,
        IndexKind::Text { .. } => 3,
    }
}

/// The native write that creates `indexes`.
pub fn create_request(indexes: &[Index], if_not_exists: bool) -> String {
    let entries: Vec<(String, J)> = indexes
        .iter()
        .enumerate()
        .map(|(i, idx)| {
            (
                format!("index_{}", i + 1),
                obj([(
                    "create_index",
                    obj([
                        ("spec", idx.spec()),
                        ("if_not_exists", J::Bool(if_not_exists)),
                    ]),
                )]),
            )
        })
        .collect();
    crate::edit::script_text("dbine_create_indexes", entries)
}

/// The native write that drops one index.
pub fn drop_request(index: &Index) -> String {
    crate::edit::script_text(
        "dbine_drop_index",
        vec![(
            "drop".to_string(),
            obj([("drop_index", obj([("spec", index.spec())]))]),
        )],
    )
}

/// The native write that drops every element of a label (a node takes its
/// edges along).
pub fn drop_elements(entity: Entity, label: &str) -> String {
    crate::edit::script_text(
        "dbine_drop_label",
        vec![(
            "drop".to_string(),
            obj([("drop", obj([("input", native::of_label(entity, label))]))]),
        )],
    )
}

pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = t.name.trim();
    if name.is_empty() {
        return Err(Error::Query("La etiqueta necesita un nombre.".into()));
    }
    let entity = Entity::of_kind(&t.kind);
    let (indexes, notes) = indexes_of(t)?;
    // The name as the comments show it.
    let shown_name = shown(name);
    let mut out = Vec::new();
    if parts.drop {
        let what = match entity {
            Entity::Node => {
                format!(
                    "Borra los nodos de la etiqueta {shown_name} (y sus aristas) y sus índices."
                )
            }
            Entity::Edge => {
                format!("Borra las aristas de la etiqueta {shown_name} y sus índices.")
            }
        };
        out.push(format!(
            "{}\n{}",
            comment(&what),
            drop_elements(entity, name)
        ));
        for idx in &indexes {
            out.push(drop_request(idx));
        }
    }
    if parts.create || parts.indexes {
        let mut text = vec![comment(&match entity {
            Entity::Node => format!("Etiqueta de nodos {shown_name}."),
            Entity::Edge => format!("Etiqueta de aristas {shown_name}."),
        })];
        if parts.create {
            let props: Vec<String> = t
                .columns
                .iter()
                .filter(|c| !c.name.starts_with('$'))
                .map(|c| {
                    if c.data_type.is_empty() {
                        shown(&c.name).into_owned()
                    } else {
                        format!("{} ({})", shown(&c.name), shown(&c.data_type))
                    }
                })
                .collect();
            text.push(comment(&if props.is_empty() {
                "HelixDB crea la etiqueta con su primer elemento.".to_string()
            } else {
                format!(
                    "HelixDB no declara propiedades: aparecen con el primer elemento que las tiene. Las de esta etiqueta: {}.",
                    props.join(", ")
                )
            }));
        }
        if parts.indexes {
            text.extend(notes.iter().map(|n| comment(n)));
            if !indexes.is_empty() {
                text.push(create_request(&indexes, parts.if_exists));
            }
        }
        out.push(text.join("\n"));
    }
    Ok(out.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, VectorIndex};
    use std::collections::BTreeMap;

    fn col(name: &str, ty: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            ..Default::default()
        }
    }

    fn table(kind: &str, columns: Vec<ColumnDef>, indexes: Vec<IndexDef>) -> TableSchema {
        TableSchema {
            kind: kind.into(),
            name: "Doc".into(),
            columns,
            indexes,
            ..Default::default()
        }
    }

    fn vix(column: &str, metric: Option<&str>) -> IndexDef {
        IndexDef {
            name: format!("{column}_idx"),
            columns: vec![column.into()],
            vector: Some(VectorIndex {
                algorithm: Some("hnsw".into()),
                metric: metric.map(str::to_string),
                params: BTreeMap::new(),
            }),
            ..Default::default()
        }
    }

    fn ix(column: &str, kind: Option<&str>, unique: bool, opts: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: format!("{column}_idx"),
            columns: vec![column.into()],
            unique,
            kind: kind.map(str::to_string),
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn vector_types() {
        assert_eq!(vector_dims("vector(768)"), Some(768));
        assert_eq!(vector_dims("VECTOR( 3 )"), Some(3));
        assert_eq!(vector_dims("vector"), None);
        assert_eq!(vector_dims("integer"), None);
    }

    #[test]
    fn index_definitions_become_helixdb_indexes() {
        let t = table(
            crate::LABEL,
            vec![
                col("$id", "id"),
                col("title", "string"),
                col("year", "integer"),
                col("emb", "vector(3)"),
            ],
            vec![
                vix("emb", Some("cosine")),
                ix("title", None, true, &[]),
                ix("year", Some("range"), false, &[("direction", "desc")]),
                ix("title", Some("text"), false, &[("tenant_property", "org")]),
            ],
        );
        let (indexes, notes) = indexes_of(&t).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        let kinds: Vec<&IndexKind> = indexes.iter().map(|i| &i.kind).collect();
        assert_eq!(
            kinds,
            [
                &IndexKind::Vector {
                    dims: 3,
                    metric: Some(Metric::Cosine),
                    tenant: None
                },
                &IndexKind::Equality { unique: true },
                &IndexKind::Range { descending: true },
                &IndexKind::Text {
                    tenant: Some("org".into())
                },
            ]
        );
    }

    #[test]
    fn a_vector_without_an_index_gets_a_euclidean_one() {
        let t = table(crate::LABEL, vec![col("emb", "vector(4)")], vec![]);
        let (indexes, notes) = indexes_of(&t).unwrap();
        assert_eq!(
            indexes[0].kind,
            IndexKind::Vector {
                dims: 4,
                metric: Some(Metric::Euclidean),
                tenant: None
            }
        );
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn what_helixdb_cannot_index() {
        // Inner product: HelixDB has cosine, Euclidean and Manhattan.
        let t = table(
            crate::LABEL,
            vec![col("emb", "vector(3)")],
            vec![vix("emb", Some("ip"))],
        );
        let (indexes, notes) = indexes_of(&t).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        // The vector still gets its (Euclidean) index.
        assert_eq!(indexes.len(), 1);
        // Two columns, a unique edge index: left out, said.
        let t = table(
            crate::EDGE,
            vec![col("a", "string"), col("b", "string")],
            vec![
                ix("a", None, false, &[]),
                IndexDef {
                    columns: vec!["a".into(), "b".into()],
                    ..ix("a", None, false, &[])
                },
                ix("b", None, true, &[]),
            ],
        );
        let (indexes, notes) = indexes_of(&t).unwrap();
        assert_eq!(indexes.len(), 2, "{indexes:?}");
        assert_eq!(indexes[1].kind, IndexKind::Equality { unique: false });
        assert_eq!(notes.len(), 2, "{notes:?}");
        // A vector index without a dimension can't be made.
        let t = table(
            crate::LABEL,
            vec![col("emb", "vector")],
            vec![vix("emb", None)],
        );
        assert!(indexes_of(&t).is_err());
    }

    #[test]
    fn the_script_creates_the_indexes() {
        let t = table(
            crate::LABEL,
            vec![
                col("$id", "id"),
                col("title", "string"),
                col("emb", "vector(3)"),
            ],
            vec![vix("emb", Some("l1"))],
        );
        let all = DdlParts {
            create: true,
            indexes: true,
            ..Default::default()
        };
        let text = table_ddl(&t, all).unwrap();
        assert!(text.contains("// "), "{text}");
        assert!(text.contains("title (string)"), "{text}");
        let units = crate::console::parse_located(&text).unwrap();
        assert_eq!(units.len(), 1, "{text}");
        assert!(
            text.contains(r#""node_vector""#) && text.contains(r#""manhattan""#),
            "{text}"
        );
        // Without indexes: only the comments (nothing to create).
        let only = table_ddl(
            &table(crate::LABEL, vec![col("title", "string")], vec![]),
            all,
        )
        .unwrap();
        assert!(
            crate::console::parse_located(&only).unwrap().is_empty(),
            "{only}"
        );
        // Drop: the elements, then each index on its own.
        let drop = table_ddl(
            &t,
            DdlParts {
                drop: true,
                ..Default::default()
            },
        )
        .unwrap();
        let units = crate::console::parse_located(&drop).unwrap();
        assert_eq!(units.len(), 2, "{drop}");
        assert!(drop.contains(r#""drop_index""#), "{drop}");
        assert!(drop.contains(r#""nodes_where""#), "{drop}");
    }

    /// A label or property name with a line break stays on its comment's
    /// line, whatever the line break.
    #[test]
    fn names_with_line_breaks_stay_in_their_comments() {
        for name in [
            "Doc\nMATCH (n) RETURN n",
            "Doc\rMATCH (n) RETURN n",
            "Doc\u{2028}x",
        ] {
            let mut t = table(
                crate::LABEL,
                vec![col(&format!("p{name}"), "string")],
                vec![],
            );
            t.name = name.into();
            let all = DdlParts {
                drop: true,
                create: true,
                indexes: true,
                ..Default::default()
            };
            let text = table_ddl(&t, all).unwrap();
            // The comments have no line break of their own (the request's
            // JSON keeps the name as it is, escaped where JSON needs it).
            for l in text.split('\n').filter(|l| l.starts_with("//")) {
                assert!(
                    !l.contains(['\r', '\u{2028}', '\u{2029}', '\u{85}']),
                    "{text:?}"
                );
            }
            // The drop request alone runs.
            assert_eq!(crate::console::split(&text).len(), 1, "{text:?}");
            assert!(
                !text.lines().any(|l| l.trim_start().starts_with("MATCH")),
                "{text:?}"
            );
        }
        assert_eq!(comment("a\r\nb\rc\u{2028}d"), "// a\n// b\n// c\n// d");
    }

    #[test]
    fn the_designer() {
        let d = designer();
        assert_eq!(d.kind, crate::LABEL);
        assert!(d.indexes);
        let v = d.vector_indexes.unwrap();
        assert_eq!(v.metrics, [metric::L2, metric::COSINE, metric::L1]);
        assert!(!templates().is_empty());
    }
}
