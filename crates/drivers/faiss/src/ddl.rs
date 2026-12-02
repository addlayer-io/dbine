//! The designer and DDL: a Faiss index is a table of `id` (the key), one
//! vector column (`vector(n)` or `bit(n)` for a binary index) and the
//! sidecar's fields; its vector index row says which Faiss index it is
//! (`hnsw`, `ivf` or `flat`, with a quantization), or the factory string
//! says it directly. The DDL is the console's `create`.

use crate::console::quote;
use crate::exec::apply_settings;
use crate::factory;
use crate::format::model::{Index, Metric};
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, DdlParts, DesignerSpec, Error, Field, FieldKind, Result, SyncScript, TableChange,
    TableSchema, VectorIndexSpec, VectorParamSpec,
};
use serde_json::{Map, Value};

pub const FACTORY: &str = "factory";

pub fn designer() -> DesignerSpec {
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nuevo índice",
        data_types: vec!["bigint", "vector(768)", "bit(256)", "text", "double", "boolean", "json"],
        schemas: false,
        primary_key: true,
        auto_increment: false,
        defaults: false,
        nullability: false,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: Vec::new(),
        table_options: vec![Field::new(FACTORY, "Fábrica de Faiss", FieldKind::Text)
            .placeholder("IDMap2,HNSW32,Flat")
            .help("Opcional: la cadena de faiss.index_factory. Si se escribe, manda sobre el índice vectorial del diseñador.")],
        columns_required: true,
        vector_indexes: Some(VectorIndexSpec {
            algorithms: vec!["hnsw", "ivf", "flat"],
            metrics: vec![metric::L2, metric::IP, metric::L1, metric::HAMMING],
            params: vec![
                VectorParamSpec {
                    key: param::M,
                    algorithms: vec!["hnsw"],
                    default: "32",
                },
                VectorParamSpec {
                    key: param::EF_CONSTRUCTION,
                    algorithms: vec!["hnsw"],
                    default: "40",
                },
                VectorParamSpec {
                    key: "ef_search",
                    algorithms: vec!["hnsw"],
                    default: "16",
                },
                VectorParamSpec {
                    key: param::LISTS,
                    algorithms: vec!["ivf"],
                    default: "100",
                },
                VectorParamSpec {
                    key: "nprobe",
                    algorithms: vec!["ivf"],
                    default: "1",
                },
                VectorParamSpec {
                    key: param::QUANTIZATION,
                    algorithms: Vec::new(),
                    default: "",
                },
            ],
            filter_columns: false,
        }),
    }
}

/// `vector(n)` / `bit(n)`: (dimensions, binary).
pub fn vector_type(t: &str) -> Option<(i32, bool)> {
    let t = t.trim().to_ascii_lowercase();
    let (inner, binary) = match t.strip_prefix("vector(") {
        Some(r) => (r, false),
        None => (t.strip_prefix("bit(")?, true),
    };
    let n: i32 = inner.strip_suffix(')')?.trim().parse().ok()?;
    (n > 0).then_some((n, binary))
}

/// `sq8`, `fp16`, `pq16`, `pq16x4` as the factory's codec.
fn codec(q: &str) -> Result<Option<String>> {
    let q = q.trim().to_ascii_lowercase();
    Ok(Some(match q.as_str() {
        "" | "flat" | "none" => return Ok(None),
        "sq8" | "int8" => "SQ8".into(),
        "sq4" | "int4" => "SQ4".into(),
        "sq6" => "SQ6".into(),
        "fp16" | "float16" | "sqfp16" => "SQfp16".into(),
        "bf16" | "bfloat16" | "sqbf16" => "SQbf16".into(),
        p if p.starts_with("pq") => format!("PQ{}", &p[2..]),
        _ => {
            return Err(Error::Query(format!(
                "Faiss no tiene la cuantización «{q}»: son sq8, sq4, sq6, fp16, bf16 y pq<M> (pq16, pq16x4)."
            )))
        }
    }))
}

/// What `create` gets for a table: the body of the command.
pub fn create_body(table: &TableSchema) -> Result<Map<String, Value>> {
    let vectors: Vec<(&str, i32, bool)> = table
        .columns
        .iter()
        .filter_map(|c| vector_type(&c.data_type).map(|(d, b)| (c.name.as_str(), d, b)))
        .collect();
    let (vcol, d, binary) = match vectors.as_slice() {
        [one] => *one,
        [] => {
            return Err(Error::Query(format!(
                "Un índice de Faiss necesita una columna vector(n) o bit(n), y «{}» no tiene.",
                table.name
            )))
        }
        [a, b, ..] => {
            return Err(Error::Query(format!(
                "Un índice de Faiss guarda un vector por registro, y «{}» tiene dos: {} y {}.",
                table.name, a.0, b.0
            )))
        }
    };
    if !vcol.eq_ignore_ascii_case("vector") {
        return Err(Error::Query(format!(
            "En Faiss la columna del vector se llama «vector», no «{vcol}»."
        )));
    }
    if let Some(pk) = &table.primary_key {
        if !(pk.columns.len() == 1 && pk.columns[0].eq_ignore_ascii_case("id")) {
            return Err(Error::Query(
                "La clave de un índice de Faiss es su columna «id», un entero de 64 bits.".into(),
            ));
        }
    }
    let keyed = table.primary_key.is_some();
    let vidx = table.indexes.iter().find_map(|i| {
        (i.columns
            .first()
            .is_some_and(|c| c.eq_ignore_ascii_case(vcol)))
        .then_some(i.vector.as_ref())
        .flatten()
    });
    let mut body = Map::new();
    let given = table
        .options
        .get(FACTORY)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let metric_name = vidx
        .and_then(|v| v.metric.clone())
        .unwrap_or_else(|| "l2".into());
    let p = |k: &str| {
        vidx.and_then(|v| v.params.get(k))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let f = match given {
        Some(f) => f,
        None => {
            let algorithm = vidx
                .and_then(|v| v.algorithm.clone())
                .unwrap_or_else(|| "flat".into())
                .to_ascii_lowercase();
            let q = codec(&p(param::QUANTIZATION).unwrap_or_default())?;
            let inner = match (algorithm.as_str(), binary) {
                ("hnsw", true) => format!("BHNSW{}", p(param::M).unwrap_or_else(|| "32".into())),
                ("ivf" | "ivfflat" | "ivf_flat", true) => {
                    format!("BIVF{}", p(param::LISTS).unwrap_or_else(|| "100".into()))
                }
                (_, true) => "BFlat".into(),
                ("hnsw", false) => {
                    let m = p(param::M).unwrap_or_else(|| "32".into());
                    match q {
                        Some(c) => format!("HNSW{m},{c}"),
                        None => format!("HNSW{m},Flat"),
                    }
                }
                ("ivf" | "ivfflat" | "ivf_flat", false) => {
                    let lists = p(param::LISTS).unwrap_or_else(|| "100".into());
                    format!("IVF{lists},{}", q.unwrap_or_else(|| "Flat".into()))
                }
                ("flat", false) => q.unwrap_or_else(|| "Flat".into()),
                (other, _) => {
                    return Err(Error::Query(format!(
                        "Faiss no tiene el algoritmo «{other}» en el diseñador: son hnsw, ivf y flat.\nOtros índices se crean con su cadena de fábrica."
                    )))
                }
            };
            // An IVF keeps the ids in its lists; the others need an IDMap2.
            if keyed && !inner.contains("IVF") {
                format!("IDMap2,{inner}")
            } else {
                inner
            }
        }
    };
    body.insert("factory".into(), f.into());
    body.insert("d".into(), d.into());
    if !binary {
        let m = Metric::from_short(&metric_name).ok_or_else(|| {
            Error::Query(format!(
                "Faiss no tiene la distancia «{metric_name}»: tiene l2, ip, l1, linf, lp, canberra, braycurtis, jensenshannon, jaccard y naneuclidean.\nPara el coseno, usá ip con vectores normalizados."
            ))
        })?;
        body.insert("metric".into(), m.short().into());
    }
    for (k, key) in [
        ("ef_construction", "efConstruction"),
        ("ef_search", "efSearch"),
        ("nprobe", "nprobe"),
    ] {
        if let Some(v) = p(k).and_then(|s| s.parse::<u64>().ok()) {
            body.insert(key.into(), v.into());
        }
    }
    // The factory must build (a typo is said here, not when it runs).
    let mut check = crate::exec::new_index(&Value::Object(body.clone()))?;
    let _ = apply_settings(&mut check, None, None, None, &table.name);
    Ok(body)
}

pub fn table_ddl(table: &TableSchema, parts: DdlParts) -> Result<String> {
    let mut out = Vec::new();
    let name = quote(&table.name);
    if parts.drop {
        out.push(if parts.if_exists {
            format!("drop {name} {{\"if_exists\": true}}")
        } else {
            format!("drop {name}")
        });
    }
    if parts.create {
        let mut body = create_body(table)?;
        if parts.if_exists {
            body.insert("if_not_exists".into(), true.into());
        }
        let json = serde_json::to_string_pretty(&Value::Object(body)).unwrap_or_default();
        out.push(format!("create {name}\n{json}"));
    }
    Ok(out.join("\n\n"))
}

/// The factory string a table makes (for comparing two tables).
pub fn factory_of(table: &TableSchema) -> Option<String> {
    let body = create_body(table).ok()?;
    let idx: Index = crate::exec::new_index(&Value::Object(body)).ok()?;
    Some(factory::describe(&idx))
}

/// Schema sync: what Faiss changes in a file that exists is the search and
/// build settings (`set`) and the fields (a removed field leaves every
/// record). The rest needs the index made again and its vectors added
/// back, which a migration does: the sync warns and leaves it.
pub fn sync_script(changes: &[TableChange]) -> Result<SyncScript> {
    let (mut drops, mut alters, mut creates, mut warnings) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for ch in changes {
        match ch {
            TableChange::Create { table } => creates.push(table_ddl(
                table,
                DdlParts {
                    create: true,
                    ..Default::default()
                },
            )?),
            TableChange::Drop { table } => {
                warnings.push(format!(
                    "Se borra el índice {} con todos sus vectores y su archivo de campos.",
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
            TableChange::Alter { old, new } => {
                let name = quote(&new.name);
                let (fo, fnew) = (factory_of(old), factory_of(new));
                let (bo, bn) = (create_body(old).ok(), create_body(new).ok());
                let same_shape = |b: &Option<Map<String, Value>>| {
                    b.as_ref()
                        .map(|m| (m.get("d").cloned(), m.get("metric").cloned()))
                };
                if fo != fnew || same_shape(&bo) != same_shape(&bn) {
                    warnings.push(format!(
                        "Faiss no cambia el tipo, las dimensiones ni la distancia de un índice que ya existe: {} queda como está.\nPara cambiarlo hay que crearlo de nuevo y volver a agregar sus vectores (una migración lo hace).",
                        new.name
                    ));
                } else if let Some(bn) = &bn {
                    let mut set = Map::new();
                    for k in ["nprobe", "efSearch", "efConstruction"] {
                        let (a, b) = (bo.as_ref().and_then(|m| m.get(k)), bn.get(k));
                        if let (Some(b), true) = (b, a != b) {
                            set.insert(k.into(), b.clone());
                        }
                    }
                    if !set.is_empty() {
                        alters.push(format!("set {name} {}", Value::Object(set)));
                    }
                }
                for c in &old.columns {
                    let gone = !new
                        .columns
                        .iter()
                        .any(|n| n.name.eq_ignore_ascii_case(&c.name));
                    let own =
                        c.name.eq_ignore_ascii_case("id") || c.name.eq_ignore_ascii_case("vector");
                    if gone && !own {
                        warnings.push(format!(
                            "Se borra el campo {} de cada registro de {}.",
                            c.name, new.name
                        ));
                        alters.push(format!(
                            "drop_field {name} {}",
                            serde_json::json!({ "field": crate::rows::field_key(&c.name) })
                        ));
                    }
                }
            }
        }
    }
    Ok(SyncScript {
        statements: [drops, alters, creates].concat(),
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::vector::VectorIndex;
    use dbine_driver::{ColumnDef, IndexDef, KeyDef};

    fn table(algorithm: &str, params: &[(&str, &str)], keyed: bool) -> TableSchema {
        TableSchema {
            kind: "collection".into(),
            name: "docs".into(),
            columns: vec![
                ColumnDef {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    ..Default::default()
                },
                ColumnDef {
                    name: "vector".into(),
                    data_type: "vector(16)".into(),
                    ..Default::default()
                },
                ColumnDef {
                    name: "title".into(),
                    data_type: "text".into(),
                    ..Default::default()
                },
            ],
            primary_key: keyed.then(|| KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes: vec![IndexDef {
                name: "v".into(),
                columns: vec!["vector".into()],
                vector: Some(VectorIndex {
                    algorithm: Some(algorithm.into()),
                    metric: Some("ip".into()),
                    params: params
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                }),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn the_designer_row_becomes_the_factory_string() {
        let ddl = table_ddl(
            &table("hnsw", &[("m", "16"), ("ef_construction", "80")], true),
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(ddl.contains("\"factory\": \"IDMap2,HNSW16,Flat\""), "{ddl}");
        assert!(ddl.contains("\"efConstruction\": 80"), "{ddl}");
        assert!(ddl.contains("\"metric\": \"ip\""), "{ddl}");
        let ivf = create_body(&table(
            "ivf",
            &[("lists", "64"), ("quantization", "pq4")],
            true,
        ))
        .unwrap();
        assert_eq!(ivf["factory"], "IVF64,PQ4");
        let flat = create_body(&table("flat", &[("quantization", "sq8")], false)).unwrap();
        assert_eq!(flat["factory"], "SQ8");
        let mut t = table("hnsw", &[], true);
        t.options
            .insert("factory".into(), "IDMap,HNSW8,SQfp16".into());
        assert_eq!(create_body(&t).unwrap()["factory"], "IDMap,HNSW8,SQfp16");
        assert!(create_body(&table("diskann", &[], true)).is_err());
        let both = table_ddl(
            &table("flat", &[], true),
            DdlParts {
                drop: true,
                create: true,
                if_exists: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            both.starts_with("drop docs {\"if_exists\": true}\n\ncreate docs"),
            "{both}"
        );
    }
}
