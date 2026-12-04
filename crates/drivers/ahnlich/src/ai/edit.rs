//! Grid edits, inserts and deletes as AI commands, and the store designer
//! with its models. An entry is its key, an input the index model embeds
//! (text, or an image or audio clip as `0x…` hex), and its value:
//!
//! - **Insert:** `SET` with [`crate::edit::SET_BATCH`] entries per command.
//! - **Update:** `DELKEY` of the entry, then `SET` of it whole (its key,
//!   maybe a new one, with every field). The delete goes first: `SET` of the
//!   same input doesn't always replace the entry (the model's vector of a
//!   text changes with the batch it was embedded in), and `DELKEY` goes by
//!   the original input.
//! - **Delete:** `DELKEY` by key, which the proxy allows only on a store
//!   made with `STOREORIGINAL`.

use crate::dsl::ai::{self as adsl, MODELS};
use crate::edit::{value_of, SET_BATCH};
use crate::proto::ai::query as aq;
use crate::proto::keyval::{store_input::Value as Iv, AiStoreEntry, StoreInput, StoreValue};
use crate::rows;
use dbine_driver::{
    kinds, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, IndexDef, ObjectRef,
    Result, ResultColumn, RowChange, TableSchema,
};
use serde_json::Value;
use std::collections::BTreeMap;

/// The store's options in the designer.
pub const QUERY_MODEL: &str = "query_model";
pub const INDEX_MODEL: &str = "index_model";
pub const STORE_ORIGINAL: &str = "store_original";
/// The store's algorithm indexes, as `NONLINEARALGORITHMINDEX` takes them:
/// they index the vectors the model makes of the keys, not a column.
pub const ALGORITHM_INDEXES: &str = "algorithm_indexes";

/// `0x…` as bytes.
fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    if h.len() % 2 != 0 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok())
        .collect()
}

/// A key cell as the input it is (`key_type`: `string`, `image`, `audio`).
pub fn input_of(column: &str, v: &Value, key_type: &str) -> Result<StoreInput> {
    let value = match v {
        Value::Null => {
            return Err(Error::Query(format!(
                "«{column}»: una entrada del proxy de IA necesita su clave (el texto o la imagen que su modelo convierte en vector)."
            )))
        }
        Value::String(s) => match (key_type, hex_bytes(s)) {
            ("image", Some(b)) => Iv::Image(b),
            ("audio", Some(b)) => Iv::Audio(b),
            ("image" | "audio", None) => {
                return Err(Error::Query(format!(
                    "«{column}»: la clave de este almacén es {}: se escribe como 0x seguido de sus bytes en hexadecimal.",
                    if key_type == "image" { "una imagen" } else { "un audio" }
                )))
            }
            _ => Iv::RawString(s.clone()),
        },
        other => Iv::RawString(other.to_string()),
    };
    Ok(StoreInput { value: Some(value) })
}

fn key_type_of(types: &[ResultColumn]) -> &str {
    types
        .iter()
        .find(|c| c.name == rows::KEY)
        .map_or("string", |c| c.type_name.as_str())
}

/// One row as an entry: its key (`None`: the row has none) and value.
fn entry(
    columns: &[String],
    row: &[Value],
    types: &[ResultColumn],
) -> Result<(Option<StoreInput>, StoreValue)> {
    let (mut key, mut value) = (None, BTreeMap::new());
    let ty = |c: &str| {
        types
            .iter()
            .find(|t| t.name == c)
            .map(|t| t.type_name.trim())
    };
    for (c, v) in columns.iter().zip(row) {
        if c == rows::KEY {
            if !v.is_null() {
                key = Some(input_of(c, v, key_type_of(types))?);
            }
        } else if c != rows::SIMILARITY {
            let binary = match ty(c) {
                Some("image") => Some(true),
                Some("audio") => Some(false),
                _ => None,
            };
            if let Some(x) = value_of(v, binary) {
                value.insert(rows::key_of(c).to_string(), x);
            }
        }
    }
    Ok((key, StoreValue { value }))
}

pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows_in: &[Vec<Value>],
) -> Result<String> {
    let (store, schema) = crate::target(target);
    if !columns.iter().any(|c| c == rows::KEY) {
        return Err(Error::Unsupported(
            "falta la columna key: en el proxy de IA cada entrada es lo que su modelo convierte en vector".into(),
        ));
    }
    let mut out = Vec::new();
    for (n, chunk) in rows_in.chunks(SET_BATCH).enumerate() {
        let mut entries = Vec::new();
        for (i, row) in chunk.iter().enumerate() {
            let at = n * SET_BATCH + i + 1;
            let (key, value) =
                entry(columns, row, types).map_err(|e| Error::Query(format!("Fila {at}: {e}")))?;
            let key = key.ok_or_else(|| {
                Error::Query(format!("Fila {at}: falta la clave (key) de la entrada."))
            })?;
            entries.push(AiStoreEntry {
                key: Some(key),
                value: Some(value),
            });
        }
        out.push(adsl::set_text(&entries, store, schema));
    }
    Ok(out.join("\n"))
}

/// The key of a change's row: in its key, else in the whole row.
fn old_key(ch: &RowChange, types: &[ResultColumn]) -> Result<StoreInput> {
    ch.key
        .iter()
        .chain(&ch.row)
        .find(|(c, v)| c == rows::KEY && !v.is_null())
        .map(|(c, v)| input_of(c, v, key_type_of(types)))
        .unwrap_or_else(|| {
            Err(Error::Unsupported(
                "el proxy de IA identifica cada entrada por su clave: hace falta la columna key, que solo tiene un almacén con STOREORIGINAL".into(),
            ))
        })
}

pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let (store, schema) = crate::target(target);
    let mut out = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let old = old_key(ch, types)?;
        let row = ch.new_row();
        if row.is_empty() {
            return Err(Error::Unsupported(
                "el proxy de IA reemplaza el valor entero de una entrada: hace falta la fila completa para editarla".into(),
            ));
        }
        let names: Vec<String> = row.iter().map(|(c, _)| c.clone()).collect();
        let cells: Vec<Value> = row.iter().map(|(_, v)| v.clone()).collect();
        let (key, value) = entry(&names, &cells, types)?;
        let key = key.ok_or_else(|| Error::Query("Una entrada no queda sin clave.".into()))?;
        out.push(adsl::delkey_text(&[old], store, schema));
        out.push(adsl::set_text(
            &[AiStoreEntry {
                key: Some(key),
                value: Some(value),
            }],
            store,
            schema,
        ));
    }
    Ok(out.join("\n"))
}

pub fn delete_script(
    target: &ObjectRef,
    keys: &[Vec<(String, Value)>],
    types: &[ResultColumn],
) -> Result<String> {
    let (store, schema) = crate::target(target);
    let inputs: Vec<StoreInput> = keys
        .iter()
        .map(|k| {
            old_key(
                &RowChange {
                    key: k.clone(),
                    set: Vec::new(),
                    row: Vec::new(),
                    ..Default::default()
                },
                types,
            )
        })
        .collect::<Result<_>>()?;
    Ok(inputs
        .chunks(crate::edit::DELETE_BATCH)
        .map(|c| adsl::delkey_text(c, store, schema))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// The value viewer's read of one entry: `GETKEY` with its original
/// input, written as [`delete_script`]'s `DELKEY` writes it (the store
/// must keep the inputs, `STOREORIGINAL`: the server says so otherwise).
pub fn cell_command(
    target: &ObjectRef,
    key: &[(String, Value)],
    types: &[ResultColumn],
) -> Result<String> {
    let (store, schema) = crate::target(target);
    let input = old_key(
        &RowChange {
            key: key.to_vec(),
            set: Vec::new(),
            row: Vec::new(),
            ..Default::default()
        },
        types,
    )?;
    Ok(adsl::getkey_text(&[input], store, schema))
}

fn model_options() -> Vec<(&'static str, &'static str)> {
    MODELS.iter().map(|(n, _)| (*n, *n)).collect()
}

/// The designer: the key's input (text, image or audio), the fields, the
/// predicate indexes and the store's models.
pub fn designer() -> DesignerSpec {
    let mut d = crate::ddl::designer();
    d.label = "Nuevo almacén de IA";
    d.data_types = vec!["string", "image", "audio"];
    // An AI store has no vector column: its algorithm indexes are written in the script.
    d.vector_indexes = None;
    d.table_options = vec![
        Field::new(QUERY_MODEL, "Modelo de consulta", FieldKind::Select(model_options()))
            .default_value("all-minilm-l6-v2")
            .help("El modelo que convierte en vector lo que busca GETSIMN."),
        Field::new(INDEX_MODEL, "Modelo de índice", FieldKind::Select(model_options()))
            .default_value("all-minilm-l6-v2")
            .help("El modelo que convierte en vector la clave de cada entrada: texto, imagen o audio según el modelo. Tiene que dar vectores del mismo tamaño que el de consulta."),
        Field::new(ALGORITHM_INDEXES, "Índices de algoritmo", FieldKind::Text)
            .placeholder("kdtree, hnsw {distance: cosine}")
            .help("Los índices que buscan entre los vectores que el modelo hace de cada clave: kdtree, hnsw, o hnsw con sus ajustes. Vacío: ninguno, y cada búsqueda recorre todas las entradas."),
        Field::new(STORE_ORIGINAL, "Guardar la entrada original", FieldKind::Bool)
            .default_value("true")
            .help("Guarda el texto o la imagen de cada entrada (STOREORIGINAL): sin eso el almacén no los muestra y no se puede borrar una entrada por su clave."),
    ];
    d
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![CreateTemplate {
        kind: kinds::COLLECTION,
        label: "Nuevo almacén de IA (script)",
        template: "# Un almacén de textos con el modelo all-minilm-l6-v2, que guarda cada texto original y tiene un índice de predicado sobre un campo.\n\
CREATESTORE {name} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (autor) STOREORIGINAL"
            .into(),
    }]
}

fn model_option(t: &TableSchema, key: &str) -> Result<i32> {
    let v = t
        .options
        .get(key)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all-minilm-l6-v2".into());
    MODELS
        .iter()
        .find(|(n, _)| *n == v)
        .map(|(_, m)| *m as i32)
        .ok_or_else(|| Error::Query(format!("«{v}» no es un modelo del proxy de IA de Ahnlich.")))
}

/// The `CREATESTORE` of `t`: its models and whether it keeps its inputs
/// from the options, its predicate indexes, and the algorithm indexes the
/// table names.
/// The store `t` describes, whole: its models, whether it keeps its inputs,
/// its predicate and algorithm indexes.
pub fn plan(t: &TableSchema) -> Result<aq::CreateStore> {
    let parts = DdlParts {
        create: true,
        indexes: true,
        ..Default::default()
    };
    let name = t.name.trim();
    crate::ddl::check_name(name)?;
    let (predicates, indexes) = index_parts(t)?;
    Ok(aq::CreateStore {
        store: name.to_string(),
        query_model: model_option(t, QUERY_MODEL)?,
        index_model: model_option(t, INDEX_MODEL)?,
        predicates,
        non_linear_indices: indexes,
        error_if_exists: !parts.if_exists,
        store_original: t
            .options
            .get(STORE_ORIGINAL)
            .is_none_or(|v| v.trim() != "false"),
        schema: schema_of(t),
    })
}

fn schema_of(t: &TableSchema) -> Option<String> {
    t.schema
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != crate::dsl::PUBLIC)
        .map(str::to_string)
}

/// The predicate fields and the algorithm indexes of `t`.
#[allow(clippy::type_complexity)]
fn index_parts(
    t: &TableSchema,
) -> Result<(
    Vec<String>,
    Vec<crate::proto::algorithm::nonlinear::NonLinearIndex>,
)> {
    let mut predicates: Vec<String> = Vec::new();
    let mut indexes = algorithm_option(t)?;
    for ix in &t.indexes {
        if ix.vector.is_some() {
            indexes.push(algorithm_index(ix));
            continue;
        }
        for c in &ix.columns {
            let field = rows::key_of(c.trim()).to_string();
            if field != rows::KEY && !predicates.contains(&field) {
                predicates.push(field);
            }
        }
    }
    Ok((predicates, indexes))
}

pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = t.name.trim();
    crate::ddl::check_name(name)?;
    let schema = t
        .schema
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != crate::dsl::PUBLIC)
        .map(str::to_string);
    let mut predicates: Vec<String> = Vec::new();
    let mut indexes = algorithm_option(t)?;
    for ix in &t.indexes {
        if ix.vector.is_some() {
            indexes.push(algorithm_index(ix));
            continue;
        }
        for c in &ix.columns {
            let field = rows::key_of(c.trim()).to_string();
            if field != rows::KEY && !predicates.contains(&field) {
                predicates.push(field);
            }
        }
    }
    let create = aq::CreateStore {
        store: name.to_string(),
        query_model: model_option(t, QUERY_MODEL)?,
        index_model: model_option(t, INDEX_MODEL)?,
        predicates: if parts.indexes {
            predicates.clone()
        } else {
            Vec::new()
        },
        non_linear_indices: if parts.indexes {
            indexes.clone()
        } else {
            Vec::new()
        },
        error_if_exists: !parts.if_exists || parts.drop,
        store_original: t
            .options
            .get(STORE_ORIGINAL)
            .is_none_or(|v| v.trim() != "false"),
        schema,
    };
    let mut out = Vec::new();
    if parts.drop {
        out.push(format!(
            "DROPSTORE {}{}{}",
            crate::dsl::name(name),
            if parts.if_exists { " IF EXISTS" } else { "" },
            crate::dsl::schema_clause(create.schema.as_deref())
        ));
    }
    if parts.create {
        out.push(adsl::create_text(&create));
    } else if parts.indexes {
        // The indexes alone (a clone makes them after its data).
        let at = crate::dsl::in_store(name, create.schema.as_deref());
        if !predicates.is_empty() {
            let keys: Vec<String> = predicates.iter().map(|k| crate::dsl::name(k)).collect();
            out.push(format!("CREATEPREDINDEX ({}) {at}", keys.join(", ")));
        }
        if !indexes.is_empty() {
            let list: Vec<String> = indexes.iter().map(crate::dsl::index).collect();
            out.push(format!(
                "CREATENONLINEARALGORITHMINDEX ({}) {at}",
                list.join(", ")
            ));
        }
    }
    Ok(out.join("\n"))
}

/// The algorithm indexes of the store's option ([`ALGORITHM_INDEXES`]).
fn algorithm_option(
    t: &TableSchema,
) -> Result<Vec<crate::proto::algorithm::nonlinear::NonLinearIndex>> {
    let Some(text) = t
        .options
        .get(ALGORITHM_INDEXES)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return Ok(Vec::new());
    };
    match crate::dsl::parse(&format!("CREATENONLINEARALGORITHMINDEX ({text}) IN x")) {
        Ok(crate::dsl::Command::CreateNonLinearAlgorithmIndex(r)) => Ok(r.non_linear_indices),
        _ => Err(Error::Query(format!(
            "«{text}» no son índices de algoritmo de Ahnlich: kdtree, hnsw o hnsw {{distance: cosine, …}}."
        ))),
    }
}

/// A vector index row as the store's algorithm index: KD-tree, or HNSW
/// with its distance.
fn algorithm_index(ix: &IndexDef) -> crate::proto::algorithm::nonlinear::NonLinearIndex {
    use crate::proto::algorithm::nonlinear::{non_linear_index::Index, HnswConfig, KdTreeConfig};
    let v = ix.vector.as_ref();
    let kd = v
        .and_then(|v| v.algorithm.as_deref())
        .is_some_and(|a| a.eq_ignore_ascii_case("kdtree"));
    let index = if kd {
        Index::Kdtree(KdTreeConfig {})
    } else {
        Index::Hnsw(HnswConfig {
            distance: v
                .and_then(|v| v.metric.as_deref())
                .and_then(crate::dsl::distance_of)
                .map(|d| d as i32),
            ..Default::default()
        })
    };
    crate::proto::algorithm::nonlinear::NonLinearIndex { index: Some(index) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::ai::{parse, AiCommand};
    use dbine_driver::ColumnDef;
    use serde_json::json;

    fn target() -> ObjectRef {
        ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "docs".into(),
        }
    }

    fn types(key: &str) -> Vec<ResultColumn> {
        vec![
            ResultColumn::new("key", key),
            ResultColumn::new("lang", "string"),
        ]
    }

    #[test]
    fn cell_command_quotes_the_key() {
        let key = vec![("key".to_string(), json!("a b\"c\\d;e]"))];
        let s = cell_command(&target(), &key, &types("string")).unwrap();
        let d = delete_script(&target(), std::slice::from_ref(&key), &types("string")).unwrap();
        // The input exactly as DELKEY writes it, read back as GETKEY.
        assert_eq!(s, d.replacen("DELKEY", "GETKEY", 1));
        assert!(matches!(parse(&s).unwrap(), AiCommand::GetKey(_)), "{s}");
        assert!(cell_command(&target(), &[], &types("string")).is_err());
    }

    #[test]
    fn edits_go_by_the_key() {
        let cols = vec!["key".to_string(), "similarity".into(), "lang".into()];
        let s = insert_script(
            &target(),
            &cols,
            &types("string"),
            &[vec![json!("el perro"), json!(0.5), json!("es")]],
        )
        .unwrap();
        assert_eq!(s, "SET (([el perro], {lang: es})) IN docs");
        assert!(matches!(parse(&s).unwrap(), AiCommand::Set(_)));
        let ch = RowChange {
            key: vec![("key".into(), json!("el perro"))],
            set: vec![("key".into(), json!("el gato"))],
            row: vec![
                ("key".into(), json!("el perro")),
                ("lang".into(), json!("es")),
            ],
            ..Default::default()
        };
        assert_eq!(
            update_script(&target(), &[ch], &types("string")).unwrap(),
            "DELKEY ([el perro]) IN docs\nSET (([el gato], {lang: es})) IN docs"
        );
        let d = delete_script(
            &target(),
            &[vec![("key".into(), json!("0x00FF"))]],
            &types("image"),
        )
        .unwrap();
        assert_eq!(d, "DELKEY ([/x00ff]) IN docs");
        assert!(matches!(parse(&d).unwrap(), AiCommand::DelKey(_)));
        // An image key that isn't hex, a row without a key, no key column.
        assert!(delete_script(
            &target(),
            &[vec![("key".into(), json!("cat"))]],
            &types("image")
        )
        .is_err());
        assert!(delete_script(
            &target(),
            &[vec![("lang".into(), json!("es"))]],
            &types("string")
        )
        .is_err());
        assert!(matches!(
            insert_script(&target(), &["lang".into()], &[], &[vec![json!("x")]]),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn the_store_s_ddl_with_its_models() {
        let mut t = TableSchema {
            kind: kinds::COLLECTION.into(),
            name: "fotos".into(),
            columns: vec![ColumnDef {
                name: "key".into(),
                data_type: "image".into(),
                ..Default::default()
            }],
            indexes: vec![IndexDef {
                name: "autor".into(),
                columns: vec!["autor".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        t.options
            .insert(QUERY_MODEL.into(), "clip-vit-b32-text".into());
        t.options
            .insert(INDEX_MODEL.into(), "clip-vit-b32-image".into());
        let parts = DdlParts {
            create: true,
            indexes: true,
            ..Default::default()
        };
        let s = table_ddl(&t, parts).unwrap();
        assert_eq!(
            s,
            "CREATESTORE fotos QUERYMODEL clip-vit-b32-text INDEXMODEL clip-vit-b32-image PREDICATES (autor) STOREORIGINAL"
        );
        assert!(matches!(parse(&s).unwrap(), AiCommand::CreateStore(_)));
        let only = DdlParts {
            indexes: true,
            ..Default::default()
        };
        assert_eq!(
            table_ddl(&t, only).unwrap(),
            "CREATEPREDINDEX (autor) IN fotos"
        );
        t.options.insert(
            ALGORITHM_INDEXES.into(),
            "kdtree, hnsw {distance: cosine}".into(),
        );
        assert!(table_ddl(&t, parts)
            .unwrap()
            .contains("NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine})"));
        t.options.insert(ALGORITHM_INDEXES.into(), "flat".into());
        assert!(table_ddl(&t, parts).is_err());
        t.options.remove(ALGORITHM_INDEXES);
        t.options.insert(STORE_ORIGINAL.into(), "false".into());
        t.options.insert(INDEX_MODEL.into(), "gpt".into());
        assert!(table_ddl(&t, parts).is_err());
        let d = designer();
        let keys: Vec<&str> = d.table_options.iter().map(|f| f.key).collect();
        assert_eq!(
            keys,
            [QUERY_MODEL, INDEX_MODEL, ALGORITHM_INDEXES, STORE_ORIGINAL]
        );
        assert!(templates()[0].template.contains("STOREORIGINAL"));
    }
}
