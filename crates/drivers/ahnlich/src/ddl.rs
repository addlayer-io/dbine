//! The store designer ("Nuevo almacén") and the commands built from a
//! [`TableSchema`].
//!
//! How a store is a `TableSchema` (the same both ways: what
//! [`crate::schema`] reads is what this writes):
//!
//! - **Columns.** `key`, `vector(n)`: the vector every entry is keyed by;
//!   its size is the store's dimension. Then the value's fields (`string`,
//!   or `image` / `audio` for binary ones): Ahnlich has no schema for
//!   values, so they're only told about in a comment. A table of another
//!   engine keys the store by its first dense vector column (`vector(n)`,
//!   `halfvec(n)`, `VECTOR(n, FLOAT32)`…); Ahnlich keeps float32, and a
//!   second vector is a field, as text.
//! - **Vector indexes** ([`IndexDef::vector`]) on `key`: `kdtree` (always
//!   Euclidean) and `hnsw` with its distance (`l2`, `cosine`, `ip` are
//!   Ahnlich's `euclidean`, `cosine`, `dotproduct`), `m`
//!   (`maximum_connections`, 16 by default) and `ef_construction` (100);
//!   its other settings (`maximum_connections_zero`, `extend_candidates`,
//!   `keep_pruned_connections`) are the index's options. One of each at
//!   most. `flat` is no index at all: Ahnlich searches every entry
//!   without one.
//! - **Predicate indexes**: the other indexes, one field each. Ahnlich has
//!   no unique or partial ones: they're made plain, and the script says so.

use crate::dsl;
use crate::edit::is_vector_type;
use crate::proto::algorithm::algorithms::DistanceMetric;
use crate::proto::algorithm::nonlinear::{
    non_linear_index::Index, HnswConfig, KdTreeConfig, NonLinearIndex,
};
use crate::proto::db::query as q;
use crate::rows;
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, IndexDef, Result, TableSchema,
    VectorIndexSpec, VectorParamSpec,
};

pub fn designer() -> DesignerSpec {
    let p = |key: &'static str, default: &'static str| VectorParamSpec {
        key,
        algorithms: vec!["hnsw"],
        default,
    };
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nuevo almacén",
        data_types: vec!["vector(768)", "string", "image", "audio"],
        schemas: true,
        // The vector is every entry's key: no column makes it.
        primary_key: false,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: Vec::new(),
        table_options: Vec::new(),
        columns_required: true,
        vector_indexes: Some(VectorIndexSpec {
            algorithms: vec!["hnsw", "kdtree"],
            metrics: vec![metric::L2, metric::COSINE, metric::IP],
            params: vec![p(param::M, "16"), p(param::EF_CONSTRUCTION, "100")],
            filter_columns: false,
        }),
    }
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![CreateTemplate {
        kind: kinds::COLLECTION,
        label: "Nuevo almacén (script)",
        template: "# Un almacén de vectores de 768 dimensiones, con índices de predicado sobre dos campos y un índice HNSW por coseno.\n\
CREATESTORE {name} DIMENSION 768 PREDICATES (autor, tema) NONLINEARALGORITHMINDEX (hnsw {distance: cosine})"
            .into(),
    }]
}

/// A store's name, checked.
pub fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(Error::Query("Falta el nombre del almacén.".into()));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::Query(format!(
            "El nombre de almacén «{name}» no es válido: sin caracteres de control."
        )));
    }
    Ok(())
}

/// The size of a vector type (`vector(768)`, `VECTOR(768, FLOAT32)`,
/// `F32_BLOB(768)`…): its first number.
pub fn dims_of(data_type: &str) -> Option<u32> {
    let inner = data_type.split_once('(')?.1;
    inner
        .split([',', ')'])
        .map(str::trim)
        .find_map(|a| a.parse::<u32>().ok())
        .filter(|d| *d > 0)
}

/// What a store is made of.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// The `CREATESTORE` (with the predicates and indexes).
    pub create: q::CreateStore,
    /// Said above the create (Spanish).
    pub notes: Vec<String>,
}

/// The column that is the store's key: `key`, else the first dense vector.
pub fn key_column(t: &TableSchema) -> Option<&ColumnDef> {
    let vector = |c: &&ColumnDef| is_vector_type(&c.data_type);
    t.columns
        .iter()
        .find(|c| c.name.trim() == rows::KEY && vector(c))
        .or_else(|| t.columns.iter().find(vector))
}

/// An HNSW index's settings from an index row.
fn hnsw(ix: &IndexDef, column: &str) -> Result<HnswConfig> {
    let vi = ix.vector.as_ref();
    let distance = match vi
        .and_then(|v| v.metric.as_deref())
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(m) => Some(dsl::distance_of(m).ok_or_else(|| {
            Error::Query(format!(
                "«{column}»: Ahnlich no tiene la distancia «{m}» (usá l2, cosine o ip)."
            ))
        })? as i32),
        None => None,
    };
    let num = |k: &str, from: Option<&String>| -> Result<Option<u32>> {
        from.map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<u32>().ok().filter(|n| *n > 0).ok_or_else(|| {
                    Error::Query(format!(
                        "«{column}»: «{k}» tiene que ser un número entero mayor que cero."
                    ))
                })
            })
            .transpose()
    };
    let params = vi.map(|v| &v.params);
    let flag = |k: &str| -> Result<Option<bool>> {
        match ix.options.get(k).map(|s| s.trim()) {
            None | Some("") => Ok(None),
            Some("true") => Ok(Some(true)),
            Some("false") => Ok(Some(false)),
            Some(other) => Err(Error::Query(format!(
                "«{column}»: «{k}» es true o false, no «{other}»."
            ))),
        }
    };
    Ok(HnswConfig {
        distance,
        maximum_connections: num(param::M, params.and_then(|p| p.get(param::M)))?,
        ef_construction: num(
            param::EF_CONSTRUCTION,
            params.and_then(|p| p.get(param::EF_CONSTRUCTION)),
        )?,
        maximum_connections_zero: num(
            "maximum_connections_zero",
            ix.options.get("maximum_connections_zero"),
        )?,
        extend_candidates: flag("extend_candidates")?,
        keep_pruned_connections: flag("keep_pruned_connections")?,
    })
}

/// The store `t` describes.
pub fn plan(t: &TableSchema) -> Result<Plan> {
    let name = t.name.trim();
    check_name(name)?;
    let Some(key) = key_column(t) else {
        return Err(Error::Query(format!(
            "{name}: Ahnlich guarda vectores, y a esta tabla le falta uno: agregá una columna key de tipo vector(768) (su tamaño es la dimensión del almacén)."
        )));
    };
    let key_name = key.name.trim().to_string();
    let Some(dimension) = dims_of(&key.data_type) else {
        return Err(Error::Query(format!(
            "Falta la dimensión del vector «{key_name}» (por ejemplo vector(768))."
        )));
    };
    let mut out = Plan::default();
    let elem = key.data_type.to_ascii_lowercase();
    if [
        "float64", "double", "int8", "uint8", "bit", "float16", "halfvec", "bfloat16",
    ]
    .iter()
    .any(|e| elem.contains(e))
    {
        out.notes.push(format!(
            "«{key_name}»: Ahnlich guarda vectores float32; los valores se escriben como float32."
        ));
    }
    if key_name != rows::KEY {
        out.notes.push(format!(
            "«{key_name}» es la clave de cada entrada (la columna key de Ahnlich)."
        ));
    }
    let fields: Vec<&str> = t
        .columns
        .iter()
        .map(|c| c.name.trim())
        .filter(|c| !c.is_empty() && *c != key_name)
        .collect();
    if !fields.is_empty() {
        out.notes.push(format!(
            "Campos de los valores: {}. Ahnlich no tiene esquema de valores: se guardan como llegan, como texto; solo sus índices de predicado se crean.",
            fields.join(", ")
        ));
    }
    let mut predicates: Vec<String> = Vec::new();
    let mut indexes: Vec<NonLinearIndex> = Vec::new();
    for ix in &t.indexes {
        let ix_name = ix.name.trim();
        if ix.vector.is_some() {
            let on: Vec<&str> = ix.columns.iter().map(|c| c.trim()).collect();
            if on != [key_name.as_str()] {
                out.notes.push(format!(
                    "Índice «{ix_name}»: Ahnlich indexa solo el vector de la clave («{key_name}»); se deja afuera."
                ));
                continue;
            }
            let algorithm = ix
                .vector
                .as_ref()
                .and_then(|v| v.algorithm.as_deref())
                .map(|a| a.trim().to_ascii_lowercase())
                .unwrap_or_else(|| "hnsw".into());
            let made = match algorithm.as_str() {
                "kdtree" | "kd-tree" | "kd_tree" => {
                    let m = ix.vector.as_ref().and_then(|v| v.metric.as_deref()).map(str::trim);
                    if m.is_some_and(|m| !m.is_empty() && dsl::distance_of(m) != Some(DistanceMetric::Euclidean)) {
                        out.notes.push(format!(
                            "Índice «{ix_name}»: un KD-tree de Ahnlich compara por distancia euclidiana."
                        ));
                    }
                    Index::Kdtree(KdTreeConfig {})
                }
                "hnsw" => Index::Hnsw(hnsw(ix, &key_name)?),
                "flat" => {
                    out.notes.push(format!(
                        "Índice «{ix_name}»: flat es buscar en todas las entradas, lo que Ahnlich hace sin índice; no se crea."
                    ));
                    continue;
                }
                other => {
                    return Err(Error::Query(format!(
                        "Índice «{ix_name}»: Ahnlich indexa vectores con hnsw o kdtree, no con «{other}»."
                    )))
                }
            };
            let same = |i: &NonLinearIndex| {
                std::mem::discriminant(i.index.as_ref().expect("made with one"))
                    == std::mem::discriminant(&made)
            };
            if indexes.iter().any(same) {
                return Err(Error::Query(format!(
                    "{name}: Ahnlich tiene un solo índice {algorithm} por almacén."
                )));
            }
            indexes.push(NonLinearIndex { index: Some(made) });
            continue;
        }
        let mut notes = Vec::new();
        if ix.unique {
            notes.push("Ahnlich no tiene índices únicos: se crea como uno común");
        }
        if ix.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
            notes.push("Ahnlich no tiene índices parciales: se crea sobre todas las entradas");
        }
        if ix.columns.len() > 1 {
            notes.push("en Ahnlich cada índice de predicado es de un campo: se crea uno por campo");
        }
        if !notes.is_empty() {
            out.notes
                .push(format!("Índice «{ix_name}»: {}.", notes.join("; ")));
        }
        for c in &ix.columns {
            let field = rows::key_of(c.trim()).to_string();
            if c.trim() == key_name {
                out.notes.push(format!(
                    "Índice «{ix_name}»: el vector se busca por similitud, no por predicado; se deja afuera."
                ));
                continue;
            }
            if !predicates.contains(&field) {
                predicates.push(field);
            }
        }
    }
    // One order, as the definition writes them.
    indexes.sort_by_key(|i| matches!(i.index, Some(Index::Hnsw(_))));
    out.create = q::CreateStore {
        store: name.to_string(),
        dimension,
        create_predicates: predicates,
        non_linear_indices: indexes,
        error_if_exists: true,
        schema: t
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != dsl::PUBLIC)
            .map(str::to_string),
    };
    Ok(out)
}

/// A `#` comment line, on one line.
pub fn comment(s: &str) -> String {
    format!("# {}", s.replace(['\n', '\r'], " "))
}

/// `DROPSTORE`, `CREATESTORE` and the index commands, as `parts` asks.
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let plan = plan(t)?;
    let c = &plan.create;
    let mut out = Vec::new();
    if parts.drop {
        out.push(dsl::text_of(&dsl::Command::DropStore(q::DropStore {
            store: c.store.clone(),
            error_if_not_exists: !parts.if_exists,
            schema: c.schema.clone(),
        })));
    }
    if parts.create {
        let mut lines: Vec<String> = plan.notes.iter().map(|n| comment(n)).collect();
        let mut create = c.clone();
        create.error_if_exists = !(parts.if_exists && !parts.drop);
        if !parts.indexes {
            create.create_predicates.clear();
            create.non_linear_indices.clear();
        }
        lines.push(dsl::text_of(&dsl::Command::CreateStore(create)));
        out.push(lines.join("\n"));
    } else if parts.indexes {
        if !c.create_predicates.is_empty() {
            out.push(dsl::text_of(&dsl::Command::CreatePredIndex(
                q::CreatePredIndex {
                    store: c.store.clone(),
                    predicates: c.create_predicates.clone(),
                    schema: c.schema.clone(),
                },
            )));
        }
        if !c.non_linear_indices.is_empty() {
            out.push(dsl::text_of(&dsl::Command::CreateNonLinearAlgorithmIndex(
                q::CreateNonLinearAlgorithmIndex {
                    store: c.store.clone(),
                    non_linear_indices: c.non_linear_indices.clone(),
                    schema: c.schema.clone(),
                },
            )));
        }
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{parse, Command};
    use dbine_driver::VectorIndex;
    use std::collections::BTreeMap;

    fn col(name: &str, t: &str) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: t.into(),
            nullable: true,
            ..Default::default()
        }
    }

    fn vix(name: &str, algorithm: &str, metric: Option<&str>, params: &[(&str, &str)]) -> IndexDef {
        IndexDef {
            name: name.into(),
            columns: vec!["key".into()],
            vector: Some(VectorIndex {
                algorithm: Some(algorithm.into()),
                metric: metric.map(str::to_string),
                params: params
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }),
            ..Default::default()
        }
    }

    fn table() -> TableSchema {
        TableSchema {
            kind: kinds::COLLECTION.into(),
            schema: Some("public".into()),
            name: "docs".into(),
            columns: vec![
                col("key", "vector(3)"),
                col("lang", "string"),
                col("img", "image"),
            ],
            indexes: vec![
                IndexDef {
                    name: "lang".into(),
                    columns: vec!["lang".into()],
                    ..Default::default()
                },
                vix(
                    "hnsw",
                    "hnsw",
                    Some("cosine"),
                    &[("m", "24"), ("ef_construction", "100")],
                ),
                vix("kdtree", "kdtree", Some("l2"), &[]),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn a_table_schema_is_a_createstore() {
        let script = table_ddl(
            &table(),
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        let (notes, create) = script.rsplit_once('\n').unwrap();
        assert_eq!(
            create,
            "CREATESTORE docs DIMENSION 3 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24})"
        );
        assert!(
            notes.starts_with("# Campos de los valores: lang, img."),
            "{notes}"
        );
        assert!(matches!(parse(create).unwrap(), Command::CreateStore(_)));
        // Drop first, guarded; in its schema; indexes apart.
        let mut t = table();
        t.schema = Some("tenant_1".into());
        let script = table_ddl(
            &t,
            DdlParts {
                drop: true,
                if_exists: true,
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let lines: Vec<&str> = script.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            lines,
            [
                "DROPSTORE docs IF EXISTS SCHEMA tenant_1",
                "CREATESTORE docs DIMENSION 3 SCHEMA tenant_1"
            ]
        );
        let script = table_ddl(
            &table(),
            DdlParts {
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            script,
            "CREATEPREDINDEX (lang) IN docs\nCREATENONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24}) IN docs"
        );
        // IF NOT EXISTS without a drop.
        let script = table_ddl(
            &table(),
            DdlParts {
                create: true,
                if_exists: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            script.ends_with("CREATESTORE IF NOT EXISTS docs DIMENSION 3"),
            "{script}"
        );
    }

    #[test]
    fn another_engine_s_table() {
        // pgvector: an id, a vector column with an HNSW index, a unique
        // index and a second vector.
        let t = TableSchema {
            kind: kinds::TABLE.into(),
            schema: Some("public".into()),
            name: "items".into(),
            columns: vec![
                col("id", "bigint"),
                col("embedding", "halfvec(4)"),
                col("other", "vector(2)"),
            ],
            indexes: vec![
                IndexDef {
                    name: "items_id".into(),
                    columns: vec!["id".into()],
                    unique: true,
                    ..Default::default()
                },
                IndexDef {
                    columns: vec!["embedding".into()],
                    ..vix(
                        "items_emb",
                        "hnsw",
                        Some("ip"),
                        &[("m", "16"), ("ef_construction", "64")],
                    )
                },
            ],
            ..Default::default()
        };
        let p = plan(&t).unwrap();
        assert_eq!(p.create.dimension, 4);
        assert_eq!(p.create.create_predicates, ["id"]);
        match &p.create.non_linear_indices[0].index {
            Some(Index::Hnsw(c)) => {
                assert_eq!(c.distance, Some(DistanceMetric::DotProduct as i32));
                assert_eq!(c.ef_construction, Some(64));
                assert_eq!(c.maximum_connections, Some(16));
            }
            other => panic!("{other:?}"),
        }
        let notes = p.notes.join("\n");
        assert!(notes.contains("float32"), "{notes}");
        assert!(notes.contains("«embedding» es la clave"), "{notes}");
        assert!(notes.contains("únicos"), "{notes}");
        // No vector: refused, saying what's missing.
        let t = TableSchema {
            name: "x".into(),
            columns: vec![col("id", "int")],
            ..Default::default()
        };
        assert!(plan(&t).unwrap_err().to_string().contains("vector(768)"));
        // A vector without its size; an unknown algorithm; two HNSW.
        let t = TableSchema {
            name: "x".into(),
            columns: vec![col("key", "vector")],
            ..Default::default()
        };
        assert!(plan(&t).unwrap_err().to_string().contains("dimensión"));
        let mut t = table();
        t.indexes = vec![vix("i", "ivfflat", None, &[])];
        assert!(plan(&t).unwrap_err().to_string().contains("ivfflat"));
        let mut t = table();
        t.indexes = vec![vix("a", "hnsw", None, &[]), vix("b", "hnsw", None, &[])];
        assert!(plan(&t).is_err());
        let mut t = table();
        t.indexes = vec![vix("f", "flat", None, &[])];
        assert!(plan(&t).unwrap().create.non_linear_indices.is_empty());
    }

    #[test]
    fn the_index_options_go_too() {
        let mut t = table();
        let mut ix = vix("hnsw", "hnsw", None, &[]);
        ix.options = BTreeMap::from([
            ("maximum_connections_zero".to_string(), "48".to_string()),
            ("extend_candidates".to_string(), "true".to_string()),
        ]);
        t.indexes = vec![ix];
        let create = plan(&t).unwrap().create;
        assert_eq!(
            dsl::index(&create.non_linear_indices[0]),
            "hnsw {maximum_connections_zero: 48, extend_candidates: true}"
        );
        assert_eq!(dims_of("VECTOR(768, FLOAT32)"), Some(768));
        assert_eq!(dims_of("F32_BLOB(3)"), Some(3));
        assert_eq!(dims_of("vector"), None);
        assert_eq!(designer().kind, "collection");
        assert!(templates()[0].template.contains("CREATESTORE {name}"));
    }
}
