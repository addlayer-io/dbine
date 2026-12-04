//! The collection designer of Solr and the scripts built from it, in the
//! console syntax `execute` runs:
//!
//! - a collection (a core on a standalone server) is created with DBine's
//!   `PUT /solr/<name>` and dropped with `DELETE /solr/<name>` (see
//!   [`crate::QUERY_HELP`]): the driver turns them into a CoreAdmin or a
//!   Collections API call depending on the server's mode, so one script
//!   works on both;
//! - its fields are one `POST /solr/<name>/schema` with an `add-field` list
//!   (Schema API, managed schema as in the `_default` configset);
//! - rows are `POST /solr/<name>/update?commit=true` with a JSON array.
//!
//! The uniqueKey comes from the configset (`id` in `_default`) and can't be
//! changed through the Schema API, so the designer has no primary key and
//! a `string` column named `id` is left out of `add-field`.
//!
//! A vector column (`knn_vector(768)`) gets its `DenseVectorField` field
//! type in the same request (`add-field-type` before `add-field`), with its
//! vector index's distance and HNSW parameters (see [`crate::vectors`]).
//! The designer's indexes are those vector indexes only: Solr indexes each
//! field by its own definition. A vector column without a vector index is
//! `indexed: false` (no HNSW graph), so it reads back the same.

use crate::vectors::{self, VectorType};
use dbine_driver::{
    kinds, ColumnDef, CreateTemplate, DdlParts, DesignerSpec, Error, Field, FieldKind, IndexDef,
    KeyDef, ObjectRef, Result, RowChange, TableSchema,
};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;
use std::collections::BTreeMap;

/// Documents per `update` request of an insert script.
const UPDATE_BATCH: usize = 500;

/// Vector dimensions every Solr 9 takes: Lucene's default codec stops at
/// 1024; Solr's `SchemaCodecFactory` takes more, by default from 9.5
/// (SOLR-17046) and only when configured in 9.4 (SOLR-17045).
pub(crate) const MAX_DIMS: u32 = 1024;

/// Fields the `_default` configset already defines (besides `id`).
pub(crate) const BUILTIN_FIELDS: &[&str] = &["_version_", "_root_", "_nest_path_", "_text_"];

/// Field properties the designer offers, as Solr spells them.
const FIELD_FLAGS: &[&str] = &["multiValued", "indexed", "stored", "docValues"];

/// A yes / no option that can also be left to the field type's default.
fn tri_field(key: &'static str, label: &'static str, help: &'static str) -> Field {
    Field::new(
        key,
        label,
        FieldKind::Select(vec![("", "Por defecto"), ("true", "Sí"), ("false", "No")]),
    )
    .help(help)
}

pub fn designer() -> DesignerSpec {
    DesignerSpec {
        kind: kinds::COLLECTION,
        label: "Nueva colección",
        data_types: vec![
            "string",
            "text_general",
            "text_en",
            "text_ws",
            "text_gen_sort",
            "pint",
            "plong",
            "pfloat",
            "pdouble",
            "boolean",
            "pdate",
            "binary",
            "location",
            "location_rpt",
            "rank",
            "strings",
            "pints",
            "plongs",
            "pfloats",
            "pdoubles",
            "booleans",
            "pdates",
            // 1024 dimensions at most on every Solr 9 (more from 9.5, see
            // `collection_ddl`).
            "knn_vector(1024)",
            "knn_vector(1024, BYTE)",
        ],
        schemas: false,
        primary_key: false,
        auto_increment: false,
        defaults: true,
        nullability: true,
        comments: false,
        // Only vector indexes: a vector field's HNSW graph (see `vectors`).
        indexes: true,
        foreign_keys: false,
        column_options: vec![
            tri_field("multiValued", "Multivaluado", "Sí: el campo guarda una lista de valores."),
            tri_field("indexed", "Indexado", "No: el campo se guarda pero no se puede buscar."),
            tri_field("stored", "Almacenado", "No: se puede buscar pero no se devuelve en los resultados."),
            tri_field("docValues", "Doc values", "Necesario para ordenar, facetar y agrupar eficientemente."),
        ],
        table_options: vec![
            Field::new("configSet", "Configset", FieldKind::Text).placeholder("_default").help(
                "En SolrCloud, con _default se crea una copia propia de la colección. En modo standalone el configset \
                 se comparte: los campos agregados se escriben en él y los ven los demás cores que lo usan.",
            ),
            Field::new("numShards", "Shards (SolrCloud)", FieldKind::Number).placeholder("1"),
            Field::new("replicationFactor", "Réplicas (SolrCloud)", FieldKind::Number).placeholder("1"),
        ],
        columns_required: false,
        vector_indexes: Some(vectors::designer_spec()),
    }
}

pub fn templates() -> Vec<CreateTemplate> {
    vec![
        CreateTemplate {
            kind: kinds::COLLECTION,
            label: "Nueva colección (script)",
            template:
                r#"# PUT /solr/<nombre> crea un core (standalone) o una colección (SolrCloud).
PUT /solr/{name}
{ "configSet": "_default", "numShards": 1, "replicationFactor": 1 }

POST /solr/{name}/schema
{
  "add-field": [
    { "name": "title", "type": "text_general", "stored": true },
    { "name": "year", "type": "pint" }
  ]
}"#
                .into(),
        },
        CreateTemplate {
            kind: "field",
            label: "Nuevo campo",
            template: r#"POST /solr/mi_coleccion/schema
{
  "add-field": { "name": "{name}", "type": "string", "indexed": true, "stored": true }
}"#
            .into(),
        },
        CreateTemplate {
            kind: "dynamic_field",
            label: "Nuevo campo dinámico",
            template: r#"POST /solr/mi_coleccion/schema
{
  "add-dynamic-field": { "name": "*_{name}", "type": "string", "indexed": true, "stored": true }
}"#
            .into(),
        },
        CreateTemplate {
            kind: "copy_field",
            label: "Nueva copia de campo (copyField)",
            template: r#"POST /solr/mi_coleccion/schema
{
  "add-copy-field": { "source": "{name}", "dest": "_text_" }
}"#
            .into(),
        },
        CreateTemplate {
            kind: "field_type",
            label: "Nuevo tipo de campo",
            template: r#"POST /solr/mi_coleccion/schema
{
  "add-field-type": {
    "name": "{name}",
    "class": "solr.TextField",
    "positionIncrementGap": "100",
    "analyzer": {
      "tokenizer": { "class": "solr.StandardTokenizerFactory" },
      "filters": [
        { "class": "solr.LowerCaseFilterFactory" },
        { "class": "solr.ASCIIFoldingFilterFactory" }
      ]
    }
  }
}"#
            .into(),
        },
    ]
}

fn opt<'a>(m: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// `"true"` / `"false"` as booleans, numbers as numbers, the rest as text.
fn scalar(v: &str) -> J {
    match v {
        "true" => J::Bool(true),
        "false" => J::Bool(false),
        _ => serde_json::from_str::<serde_json::Number>(v)
            .map_or_else(|_| J::Str(v.to_string()), J::Num),
    }
}

pub(crate) fn check_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::Query("Falta el nombre de la colección.".into()));
    }
    let ok = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !name.starts_with('-');
    if !ok || name == "admin" {
        return Err(Error::Query(format!(
            "El nombre de colección «{name}» no es válido: usá letras, números, _, - y . (sin empezar con -)."
        )));
    }
    Ok(())
}

/// The vector index of each column, checked: an index here is a vector
/// field's HNSW graph, so it has to be a vector index on one vector field,
/// and a field has one at most.
pub(crate) fn table_vector_indexes(t: &TableSchema) -> Result<Vec<(&IndexDef, VectorType)>> {
    let mut out: Vec<(&IndexDef, VectorType)> = Vec::new();
    for ix in &t.indexes {
        let name = ix.name.trim();
        if ix.vector.is_none() {
            return Err(Error::Query(format!(
                "Índice «{name}»: Solr indexa cada campo por su propia definición; aparte solo se definen los índices vectoriales. Marcalo como vectorial o quitalo."
            )));
        }
        let [col] = ix.columns.as_slice() else {
            return Err(Error::Query(format!(
                "El índice vectorial «{name}» va sobre un solo campo vectorial."
            )));
        };
        if ix.unique || ix.filter.as_deref().is_some_and(|f| !f.trim().is_empty()) {
            return Err(Error::Query(format!(
                "El índice vectorial «{name}» no puede ser único ni filtrado en Solr."
            )));
        }
        let vt = t
            .columns
            .iter()
            .find(|c| c.name.trim() == col.trim())
            .map(vectors::column_type)
            .transpose()?
            .flatten();
        let Some(vt) = vt else {
            return Err(Error::Query(format!(
                "El índice vectorial «{name}» es sobre «{col}», que no es un campo knn_vector."
            )));
        };
        if out.iter().any(|(o, _)| o.columns[0].trim() == col.trim()) {
            return Err(Error::Query(format!(
                "El campo «{col}» tiene más de un índice vectorial."
            )));
        }
        out.push((ix, vt));
    }
    Ok(out)
}

/// The vector index on column `col` (unchecked; see [`table_vector_indexes`]).
pub(crate) fn vector_index_of<'a>(t: &'a TableSchema, col: &str) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.vector.is_some() && i.columns.first().map(|c| c.trim()) == Some(col.trim()))
}

/// A vector column's field type: its name, its `add-field-type`
/// definition and whether a vector index defines it (a column without one
/// only needs the vector it holds). `None` for the other columns.
pub(crate) fn vector_field_type(
    t: &TableSchema,
    c: &ColumnDef,
) -> Result<Option<(String, Obj, bool)>> {
    let Some(vt) = vectors::column_type(c)? else {
        return Ok(None);
    };
    let ix = vector_index_of(t, &c.name);
    if ix.is_some() && opt(&c.options, "indexed") == Some("false") {
        return Err(Error::Query(format!(
            "Campo {}: tiene un índice vectorial y la opción «Indexado» en No.",
            c.name.trim()
        )));
    }
    let (name, def) = vectors::field_type(c, &vt, ix)?;
    Ok(Some((name, def, ix.is_some())))
}

/// The vector a field type holds (class, dimension, encoding): what a
/// field without a vector index needs of it.
fn holds(def: &Obj) -> Vec<&(String, J)> {
    def.iter()
        .filter(|(k, _)| matches!(k.as_str(), "class" | "vectorDimension" | "vectorEncoding"))
        .collect()
}

/// The field types of a table's vector columns, each name once, with
/// whether a vector index defines it. Two columns share one only if they
/// define the same; a column without a vector index takes any that holds
/// its vector.
pub(crate) fn vector_field_types(t: &TableSchema) -> Result<Vec<(String, Obj, bool)>> {
    table_vector_indexes(t)?;
    let mut defs = Vec::new();
    for c in &t.columns {
        defs.extend(vector_field_type(t, c)?);
    }
    // The ones a vector index defines first.
    defs.sort_by_key(|(_, _, indexed)| !indexed);
    let mut out: Vec<(String, Obj, bool)> = Vec::new();
    for (name, def, indexed) in defs {
        match out.iter().find(|(n, _, _)| *n == name) {
            Some((_, d, _)) if *d == def || (!indexed && holds(d) == holds(&def)) => {}
            Some(_) => {
                return Err(Error::Query(format!(
                    "El tipo de campo «{name}» se define distinto para dos campos vectoriales."
                )))
            }
            None => out.push((name, def, indexed)),
        }
    }
    Ok(out)
}

/// A column as an `add-field` definition. A vector column (`vector`: its
/// field type's name and whether it has a vector index, see
/// [`vector_field_type`]) without a vector index isn't indexed, unless
/// «Indexado» says so.
pub(crate) fn field_def(c: &ColumnDef, vector: Option<(&str, bool)>) -> Result<Obj> {
    let name = c.name.trim();
    let mut ty = c.data_type.trim();
    let mut unindexed = false;
    if let Some((v, indexed)) = vector {
        ty = v;
        unindexed = !indexed;
    }
    let mut multi = None;
    if let Some(base) = ty.strip_suffix("[]") {
        ty = base.trim();
        multi = Some(J::Bool(true));
    }
    if ty.is_empty() {
        return Err(Error::Query(format!("Falta el tipo del campo «{name}».")));
    }
    let mut f: Obj = vec![
        ("name".into(), J::Str(name.to_string())),
        ("type".into(), J::Str(ty.to_string())),
    ];
    for key in FIELD_FLAGS {
        let v = match opt(&c.options, key) {
            Some(v @ ("true" | "false")) => Some(J::Bool(v == "true")),
            Some(v) => {
                return Err(Error::Query(format!(
                    "Campo {name}, {key}: «{v}» no es true ni false."
                )))
            }
            None if *key == "multiValued" => multi.clone(),
            None if *key == "indexed" && unindexed => Some(J::Bool(false)),
            None => None,
        };
        if let Some(v) = v {
            f.push((key.to_string(), v));
        }
    }
    if !c.nullable {
        f.push(("required".into(), J::Bool(true)));
    }
    if let Some(d) = c
        .default_value
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        f.push(("default".into(), J::Str(d.trim_matches('\'').to_string())));
    }
    Ok(f)
}

/// `DELETE` / `PUT` of a collection plus its `add-field`s, in console
/// syntax.
pub fn collection_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = t.name.trim();
    check_name(name)?;
    let guard = |p: &str| {
        if parts.if_exists {
            format!("?{p}=true")
        } else {
            String::new()
        }
    };
    let mut out = Vec::new();
    if parts.drop {
        out.push(format!("DELETE /solr/{name}{}", guard("if_exists")));
    }
    if parts.create {
        let mut s = format!("PUT /solr/{name}{}", guard("if_not_exists"));
        let params: Obj = ["configSet", "numShards", "replicationFactor"]
            .iter()
            .filter_map(|k| opt(&t.options, k).map(|v| (k.to_string(), scalar(v))))
            .collect();
        if !params.is_empty() {
            s.push('\n');
            s.push_str(&J::Obj(params).compact());
        }
        out.push(s);

        let types: Vec<J> = vector_field_types(t)?
            .into_iter()
            .map(|(_, d, _)| J::Obj(d))
            .collect();
        let mut add = Vec::new();
        let mut replace = Vec::new();
        let mut skipped = Vec::new();
        let mut large = Vec::new();
        for c in &t.columns {
            let n = c.name.trim();
            if n.is_empty() {
                continue;
            }
            let ty = c.data_type.trim();
            let vector = vector_field_type(t, c)?.map(|(name, _, indexed)| (name, indexed));
            let vector = vector.as_ref().map(|(name, i)| (name.as_str(), *i));
            if vectors::column_type(c)?
                .and_then(|v| v.dims)
                .is_some_and(|d| d > MAX_DIMS)
            {
                large.push(n);
            }
            if BUILTIN_FIELDS.contains(&n) || (n == "id" && (ty.is_empty() || ty == "string")) {
                skipped.push(n);
            } else if n == "id" {
                replace.push(J::Obj(field_def(c, vector)?));
            } else {
                add.push(J::Obj(field_def(c, vector)?));
            }
        }
        if !add.is_empty() || !replace.is_empty() {
            let mut s = String::new();
            if !skipped.is_empty() {
                s.push_str(&format!(
                    "# Ya definidos por el configset: {}.\n",
                    comment_text(&skipped.join(", "))
                ));
            }
            if !large.is_empty() {
                s.push_str(&format!(
                    "# {}: más de {MAX_DIMS} dimensiones. Solr las toma desde la 9.5 (en la 9.4, con SchemaCodecFactory en el solrconfig.xml de la colección).\n",
                    comment_text(&large.join(", "))
                ));
            }
            s.push_str(&format!("POST /solr/{name}/schema\n{{\n"));
            let mut cmds = Vec::new();
            for (cmd, list) in [
                ("add-field-type", types),
                ("replace-field", replace),
                ("add-field", add),
            ] {
                if !list.is_empty() {
                    let items: Vec<String> = list
                        .iter()
                        .map(|f| format!("    {}", f.compact()))
                        .collect();
                    cmds.push(format!("  \"{cmd}\": [\n{}\n  ]", items.join(",\n")));
                }
            }
            s.push_str(&cmds.join(",\n"));
            s.push_str("\n}");
            out.push(s);
        }
    }
    Ok(out.join("\n\n"))
}

/// Rows as `update` requests with a JSON array (500 documents each), with
/// a commit so they're searchable right away. Nulls, `_version_` (it would
/// turn the add into an optimistic-concurrency check) and `score` are
/// dropped; lists shown as JSON text are lists again.
pub fn update_script(
    target: &ObjectRef,
    columns: &[String],
    rows: &[Vec<Value>],
) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    let mut reqs = Vec::new();
    for chunk in rows.chunks(UPDATE_BATCH) {
        let docs: Vec<String> = chunk
            .iter()
            .map(|row| {
                let doc: Obj = columns
                    .iter()
                    .zip(row)
                    .filter(|(c, v)| {
                        !v.is_null() && c.as_str() != "_version_" && c.as_str() != "score"
                    })
                    .map(|(c, v)| (c.clone(), J::from_cell(v)))
                    .collect();
                J::Obj(doc).compact()
            })
            .collect();
        reqs.push(format!(
            "POST /solr/{name}/update?commit=true\n[\n{}\n]",
            docs.join(",\n")
        ));
    }
    Ok(reqs.join("\n\n"))
}

/// [`update_script`] knowing the columns' types: BYTE vectors are written
/// as integers, and a value Solr would change without a word (a fraction,
/// past -128..127) is an error (see [`vectors::script_bytes_value`]).
pub fn insert_script_typed(
    target: &ObjectRef,
    columns: &[dbine_driver::ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
    let bytes: Vec<bool> = columns.iter().map(vectors::script_bytes).collect();
    let rows = rows
        .iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .map(|(i, v)| match (bytes.get(i), names.get(i)) {
                    (Some(true), Some(n)) => {
                        Ok(vectors::script_bytes_value(n, v)?.unwrap_or_else(|| v.clone()))
                    }
                    _ => Ok(v.clone()),
                })
                .collect::<Result<Vec<Value>>>()
        })
        .collect::<Result<Vec<_>>>()?;
    update_script(target, &names, &rows)
}

/// [`atomic_update_script`] knowing the columns' types (by name), with
/// BYTE vectors as in [`insert_script_typed`].
pub fn atomic_update_script_typed(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[dbine_driver::ResultColumn],
) -> Result<String> {
    let bytes: Vec<&str> = types
        .iter()
        .filter(|c| vectors::script_bytes(c))
        .map(|c| c.name.as_str())
        .collect();
    let mut changes = changes.to_vec();
    for ch in &mut changes {
        for (c, v) in &mut ch.set {
            if bytes.contains(&c.as_str()) {
                if let Some(ints) = vectors::script_bytes_value(c, v)? {
                    *v = ints;
                }
            }
        }
    }
    atomic_update_script(target, &changes)
}

/// Edited documents as one `update` request of atomic updates
/// (`{"id": …, "field": {"set": …}}`) with a commit. The key has to be the
/// collection's uniqueKey (a single field); `{"set": null}` removes a field.
pub fn atomic_update_script(target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    let mut docs = Vec::new();
    for ch in changes.iter().filter(|c| !c.set.is_empty()) {
        let [(k, v)] = ch.key.as_slice() else {
            return Err(Error::Unsupported(
                "las actualizaciones atómicas de Solr necesitan el uniqueKey de la colección para identificar el documento".into(),
            ));
        };
        let mut doc: Obj = vec![(k.clone(), J::from_cell(v))];
        for (c, v) in ch
            .set
            .iter()
            .filter(|(c, _)| c != k && c != "_version_" && c != "score")
        {
            doc.push((c.clone(), J::Obj(vec![("set".into(), J::from_cell(v))])));
        }
        if doc.len() > 1 {
            docs.push(J::Obj(doc).compact());
        }
    }
    if docs.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "POST /solr/{name}/update?commit=true\n[\n{}\n]",
        docs.join(",\n")
    ))
}

/// Documents as one `update` request `{"delete": [ids…]}` with a commit.
/// As in [`atomic_update_script`], the key has to be the collection's
/// uniqueKey (a single field); ids go as text (the uniqueKey is a string
/// field in practice, and Solr parses them from text anyway).
pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let name = target.name.trim();
    if name.is_empty() {
        return Err(Error::Query("Falta la colección de destino.".into()));
    }
    let mut ids = Vec::new();
    for key in keys {
        let id = match key.as_slice() {
            [(_, Value::String(s))] if !s.is_empty() => s.clone(),
            [(_, v @ (Value::Number(_) | Value::Bool(_)))] => v.to_string(),
            _ => {
                return Err(Error::Unsupported(
                    "para borrar documentos de Solr hace falta el uniqueKey de la colección para identificar cada uno".into(),
                ))
            }
        };
        ids.push(J::Str(id));
    }
    if ids.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "POST /solr/{name}/update?commit=true\n{}",
        J::Obj(vec![("delete".into(), J::Arr(ids))]).compact()
    ))
}

fn internal(n: &str) -> bool {
    n.len() > 1 && n.starts_with('_') && n.ends_with('_')
}

/// The definition of field type `name` in a `schema/fieldtypes` reply.
pub(crate) fn type_def<'a>(types: Option<&'a J>, name: &str) -> Option<&'a J> {
    types?
        .get("fieldTypes")
        .and_then(J::as_arr)?
        .iter()
        .find(|t| t.get("name").and_then(J::as_str) == Some(name))
}

fn is_false(v: Option<&J>) -> bool {
    matches!(v, Some(J::Bool(false))) || v.map(J::text).as_deref() == Some("false")
}

/// A collection as the designer's model, from `schema/fields` (explicit
/// properties only: `showDefaults=false`), its field types
/// (`schema/fieldtypes`, for the vector fields: `knn_vector(n)` and their
/// vector indexes), the uniqueKey and, on SolrCloud, its `CLUSTERSTATUS`
/// entry.
pub fn collection_schema(
    name: &str,
    fields: &J,
    types: Option<&J>,
    unique_key: Option<&str>,
    cluster: Option<&J>,
) -> TableSchema {
    let mut columns = Vec::new();
    let mut indexes = Vec::new();
    for f in fields.get("fields").and_then(J::as_arr).unwrap_or(&[]) {
        let Some(n) = f.get("name").and_then(J::as_str).filter(|n| !internal(n)) else {
            continue;
        };
        let mut options: BTreeMap<String, String> = FIELD_FLAGS
            .iter()
            .filter_map(|k| f.get(k).map(|v| (k.to_string(), v.text())))
            .collect();
        let ty = f.get("type").map(J::text).unwrap_or_default();
        let def = type_def(types, &ty);
        let mut data_type = ty.clone();
        if let Some((def, vt)) = def.and_then(|d| Some((d, VectorType::from_field_type(d)?))) {
            data_type = vt.spelling();
            options.insert(vectors::FIELD_TYPE.into(), ty.clone());
            if !is_false(f.get("indexed")) && !is_false(def.get("indexed")) {
                indexes.push(vectors::read_index(n, def));
            } else if is_false(f.get("indexed")) {
                // No vector index says it.
                options.remove("indexed");
            }
        }
        columns.push(ColumnDef {
            name: n.to_string(),
            data_type,
            nullable: f.get("required").and_then(J::as_bool) != Some(true),
            default_value: f.get("default").map(J::text),
            options,
            ..Default::default()
        });
    }
    let mut options = BTreeMap::new();
    if let Some(c) = cluster {
        if let Some(cfg) = c
            .get("configName")
            .map(J::text)
            .filter(|c| !c.ends_with(".AUTOCREATED"))
        {
            options.insert("configSet".into(), cfg);
        }
        if let Some(n) = c.get("shards").and_then(J::as_obj).map(Vec::len) {
            options.insert("numShards".into(), n.to_string());
        }
        if let Some(r) = c.get("replicationFactor") {
            options.insert("replicationFactor".into(), r.text());
        }
    }
    TableSchema {
        kind: kinds::COLLECTION.into(),
        schema: None,
        name: name.to_string(),
        primary_key: unique_key.map(|k| KeyDef {
            name: None,
            columns: vec![k.to_string()],
        }),
        columns,
        indexes,
        options,
        ..Default::default()
    }
}

/// The browse request (`GET /solr/c/select?q=*:*&rows=n`) restricted by
/// the grid's column filters: one `fq` per filter, in Lucene syntax with
/// the values escaped, then URL-encoded. Text equality is a phrase, text
/// matches are wildcards (case-sensitive on string fields), null is a
/// field without value. SQL conditions don't apply.
pub fn filtered_browse(browse: &str, filters: &[dbine_driver::ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let params: Vec<String> = filter_queries(filters)?
        .iter()
        .map(|q| format!("fq={}", url_encode(q)))
        .collect();
    Ok(add_params(browse, &params))
}

/// The grid's column filters as Lucene filter queries, one per filter (see
/// [`filtered_browse`]): `fq` parameters, or a JSON request's `filter`.
pub(crate) fn filter_queries(filters: &[dbine_driver::ColumnFilter]) -> Result<Vec<String>> {
    use dbine_driver::filter::FilterOp;
    // A term with Lucene's special characters and any whitespace (a tab
    // would split it) escaped.
    let term = |s: &str| {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if "+-&|!(){}[]^\"~*?:\\/".contains(c) || c.is_whitespace() {
                out.push('\\');
            }
            out.push(c);
        }
        out
    };
    let phrase = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    // A range's bound: escapes aren't read inside `[… TO …]`.
    let value = |v: &Value| match v {
        Value::String(s) => phrase(s),
        Value::Null => "\"\"".into(),
        other => other.to_string(),
    };
    // A value compared by equality: a number as a term, so `qty:-5` doesn't
    // read `-` as NOT.
    let equal = |v: &Value| match v {
        Value::Number(n) => term(&n.to_string()),
        other => value(other),
    };
    let mut fqs = Vec::new();
    for f in filters {
        let c = term(&f.column);
        let first = || {
            f.values.first().ok_or_else(|| {
                Error::Query(format!("el filtro de «{}» necesita un valor", f.column))
            })
        };
        let text = || {
            first().map(|v| {
                term(
                    &v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
        };
        let list = || {
            if f.values.is_empty() {
                return Err(Error::Query(format!(
                    "el filtro de «{}» necesita al menos un valor",
                    f.column
                )));
            }
            Ok(format!(
                "{c}:({})",
                f.values.iter().map(equal).collect::<Vec<_>>().join(" OR ")
            ))
        };
        let missing = format!("(*:* -{c}:[* TO *])");
        fqs.push(match f.op {
            FilterOp::Eq => format!("{c}:{}", equal(first()?)),
            FilterOp::Ne => format!("-{c}:{}", equal(first()?)),
            FilterOp::Gt => format!("{c}:{{{} TO *]", value(first()?)),
            FilterOp::Ge => format!("{c}:[{} TO *]", value(first()?)),
            FilterOp::Lt => format!("{c}:[* TO {}}}", value(first()?)),
            FilterOp::Le => format!("{c}:[* TO {}]", value(first()?)),
            FilterOp::Contains => format!("{c}:*{}*", text()?),
            FilterOp::NotContains => format!("-{c}:*{}*", text()?),
            FilterOp::StartsWith => format!("{c}:{}*", text()?),
            FilterOp::EndsWith => format!("{c}:*{}", text()?),
            FilterOp::IsNull => format!("-{c}:[* TO *]"),
            FilterOp::NotNull => format!("{c}:[* TO *]"),
            FilterOp::IsEmpty => format!("{c}:\"\""),
            FilterOp::NotEmpty => format!("+{c}:[* TO *] -{c}:\"\""),
            FilterOp::In => list()?,
            FilterOp::NotIn => format!("-{}", list()?),
            FilterOp::IsTrue => format!("{c}:true"),
            FilterOp::IsFalse => format!("{c}:false"),
            FilterOp::TrueOrNull => format!("({c}:true OR {missing})"),
            FilterOp::FalseOrNull => format!("({c}:false OR {missing})"),
            FilterOp::Sql | FilterOp::SqlRight => {
                return Err(Error::Unsupported(
                    "la búsqueda de Solr no toma condiciones SQL: se filtran en la grilla".into(),
                ))
            }
        });
    }
    Ok(fqs)
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~:*".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `params` appended to the request line (the first one) of `browse`.
fn add_params(browse: &str, params: &[String]) -> String {
    let (line, rest) = browse
        .split_once('\n')
        .map_or((browse, None), |(l, r)| (l, Some(r)));
    let sep = if line.contains('?') { '&' } else { '?' };
    let line = format!("{}{sep}{}", line.trim_end(), params.join("&"));
    match rest {
        Some(r) => format!("{line}\n{r}"),
        None => line,
    }
}

/// The browse request (filtered or not) sorted by the grid's columns: a
/// `sort=a asc,b desc` parameter. Solr's sort syntax can't quote a name, so
/// only plain field names go (letters, digits, `_`, `.`, `-`, not starting
/// with a digit or `-`); any other is refused and the grid sorts what it
/// loaded.
pub fn sorted_browse(browse: &str, sort: &[dbine_driver::SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(browse.to_string());
    }
    let plain = |c: &str| {
        c.chars()
            .next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
            && c.chars()
                .all(|x| x.is_ascii_alphanumeric() || matches!(x, '_' | '.' | '-'))
    };
    let mut seen = std::collections::HashSet::new();
    let mut keys = Vec::new();
    for k in sort {
        let c = k.column.as_str();
        if !plain(c) {
            return Err(Error::Unsupported(format!(
                "Solr no ordena en el servidor por «{c}»: su sintaxis de orden solo admite nombres simples (letras, números, «_», «.» y «-»)"
            )));
        }
        if seen.insert(c) {
            keys.push(format!("{c} {}", if k.descending { "desc" } else { "asc" }));
        }
    }
    Ok(add_params(
        browse,
        &[format!("sort={}", url_encode(&keys.join(",")))],
    ))
}

/// Text for a `#` comment line of the console script: a field's name comes
/// from the source, and a line break in it would end the comment and start
/// a request. Line breaks (CR, LF, NEL, U+2028/U+2029) and other control
/// characters become `?`.
fn comment_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                '?'
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver_elasticsearch::console::{self, Command, Request};
    use serde_json::json;

    #[test]
    fn negative_numbers_and_tabs_are_escaped() {
        use dbine_driver::{ColumnFilter, FilterOp};
        let f = |column: &str, op: FilterOp, values: Vec<Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        // `qty:-5` reads `-` as Lucene's NOT; a tab, unescaped, splits the term.
        assert_eq!(
            filter_queries(&[
                f("qty", FilterOp::Eq, vec![json!(-5)]),
                f("qty", FilterOp::In, vec![json!(-5), json!(2.5)]),
                f("t", FilterOp::Contains, vec![json!("a\tb")]),
                f("qty", FilterOp::Ge, vec![json!(-5)]),
            ])
            .unwrap(),
            // A range's bound goes as it is: escapes aren't read there.
            [
                "qty:\\-5",
                "qty:(\\-5 OR 2.5)",
                "t:*a\\\tb*",
                "qty:[-5 TO *]"
            ]
        );
    }

    #[test]
    fn filtered_browse_adds_filter_queries() {
        use dbine_driver::{ColumnFilter, FilterOp};
        let f = |column: &str, op: FilterOp, values: Vec<Value>| ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        };
        let got = filtered_browse(
            "GET /solr/books/select?q=*:*&rows=200",
            &[
                f("title", FilterOp::Eq, vec![json!("O'Brien \"Bob\" & co")]),
                f("price", FilterOp::Ge, vec![json!(10)]),
                f("name", FilterOp::StartsWith, vec![json!("a b")]),
                f("isbn", FilterOp::IsNull, vec![]),
                f("cat", FilterOp::In, vec![json!("x"), json!(2)]),
            ],
        )
        .unwrap();
        assert_eq!(
            got,
            "GET /solr/books/select?q=*:*&rows=200&fq=title:%22O%27Brien%20%5C%22Bob%5C%22%20%26%20co%22&fq=price:%5B10%20TO%20*%5D&fq=name:a%5C%20b*&fq=-isbn:%5B*%20TO%20*%5D&fq=cat:%28%22x%22%20OR%202%29"
        );
        assert!(matches!(console::parse(&got).unwrap()[0], Command::Http(_)));
        assert!(matches!(
            filtered_browse(
                "GET /solr/c/select?q=*:*",
                &[ColumnFilter {
                    column: "a".into(),
                    op: FilterOp::SqlRight,
                    values: vec![],
                    sql: Some("1".into())
                }]
            ),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn sorted_browse_adds_a_sort_param() {
        use dbine_driver::{ColumnFilter, FilterOp, SortKey};
        let k = |c: &str, d: bool| SortKey {
            column: c.into(),
            descending: d,
        };
        let b = "GET /solr/books/select?q=*:*&rows=200";
        assert_eq!(
            sorted_browse(b, &[k("price", true)]).unwrap(),
            "GET /solr/books/select?q=*:*&rows=200&sort=price%20desc"
        );
        let f = filtered_browse(
            b,
            &[ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("x")],
                sql: None,
            }],
        )
        .unwrap();
        let got = sorted_browse(
            &f,
            &[k("price", false), k("a.b-c_d", true), k("price", true)],
        )
        .unwrap();
        assert_eq!(got, "GET /solr/books/select?q=*:*&rows=200&fq=cat:%22x%22&sort=price%20asc%2Ca.b-c_d%20desc");
        assert!(matches!(console::parse(&got).unwrap()[0], Command::Http(_)));
        for bad in [
            "a b",
            "a,b",
            "x\"",
            "price desc,id",
            "1a",
            "-a",
            "field(a)",
            "",
        ] {
            assert!(
                matches!(
                    sorted_browse(b, &[k(bad, false)]),
                    Err(Error::Unsupported(_))
                ),
                "{bad}"
            );
        }
        assert_eq!(sorted_browse(b, &[]).unwrap(), b);
    }

    fn col(name: &str, ty: &str, opts: &[(&str, &str)]) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            nullable: true,
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn reqs(text: &str) -> Vec<Request> {
        console::parse(text)
            .unwrap()
            .into_iter()
            .map(|c| match c {
                Command::Http(r) => r,
                Command::Sql(s) => panic!("unexpected SQL {s}"),
            })
            .collect()
    }

    fn books() -> TableSchema {
        let mut year = col("year", "pint", &[("docValues", "true")]);
        year.nullable = false;
        year.default_value = Some("2000".into());
        TableSchema {
            kind: kinds::COLLECTION.into(),
            name: "books".into(),
            columns: vec![
                col("id", "string", &[]),
                col("_version_", "plong", &[]),
                col(
                    "title",
                    "text_general",
                    &[("stored", "true"), ("indexed", "")],
                ),
                year,
                col("tags", "string[]", &[]),
            ],
            options: [("configSet", "_default"), ("numShards", "2")]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// A field's name from the source can't add a request to the script:
    /// a line break in it stays inside the `#` note (security scan F2).
    #[test]
    fn a_line_break_in_a_field_name_stays_in_the_comment() {
        let t = TableSchema {
            kind: kinds::COLLECTION.into(),
            name: "docs".into(),
            columns: vec![
                col("id", "string", &[]),
                col("e\nDELETE /solr/prod?", "knn_vector(1536)", &[]),
            ],
            ..Default::default()
        };
        let text = collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let methods: Vec<String> = reqs(&text).into_iter().map(|r| r.method).collect();
        assert_eq!(methods, ["PUT", "POST"], "{text}");
        assert!(!text.lines().any(|l| l.starts_with("DELETE")), "{text}");
    }

    #[test]
    fn ddl_parses() {
        let text = collection_ddl(
            &books(),
            DdlParts {
                drop: true,
                if_exists: true,
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let r = reqs(&text);
        assert_eq!(r.len(), 3, "{text}");
        assert_eq!(
            (r[0].method.as_str(), r[0].path.as_str()),
            ("DELETE", "/solr/books?if_exists=true")
        );
        assert_eq!(
            (r[1].method.as_str(), r[1].path.as_str()),
            ("PUT", "/solr/books?if_not_exists=true")
        );
        let p: serde_json::Value = serde_json::from_str(r[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(p, json!({"configSet": "_default", "numShards": 2}));
        assert_eq!(r[2].path, "/solr/books/schema");
        let b: serde_json::Value = serde_json::from_str(r[2].body.as_deref().unwrap()).unwrap();
        assert_eq!(
            b["add-field"],
            json!([
                {"name": "title", "type": "text_general", "stored": true},
                {"name": "year", "type": "pint", "docValues": true, "required": true, "default": "2000"},
                {"name": "tags", "type": "string", "multiValued": true}
            ])
        );
        assert!(b.get("replace-field").is_none());
        assert!(text.contains("# Ya definidos por el configset: id, _version_."));

        let mut t = books();
        t.columns[0].data_type = "plong".into();
        let text = collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let r = reqs(&text);
        assert_eq!(r[0].path, "/solr/books");
        let b: serde_json::Value = serde_json::from_str(r[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(b["replace-field"], json!([{"name": "id", "type": "plong"}]));

        let bare = TableSchema {
            name: "b".into(),
            ..Default::default()
        };
        assert_eq!(
            collection_ddl(
                &bare,
                DdlParts {
                    create: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            "PUT /solr/b"
        );
        assert!(collection_ddl(
            &TableSchema {
                name: "a b".into(),
                ..Default::default()
            },
            DdlParts::default()
        )
        .is_err());
        let mut t = books();
        t.columns[2].data_type = String::new();
        assert!(collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn schema_round_trips() {
        let fields = J::parse(
            r#"{"fields":[{"name":"_version_","type":"plong"},{"name":"id","type":"string","required":true,"stored":true},
                {"name":"title","type":"text_general","stored":true},{"name":"tags","type":"strings","multiValued":true,"default":"x"}]}"#,
        )
        .unwrap();
        let cluster = J::parse(r#"{"configName":"books.AUTOCREATED","replicationFactor":1,"shards":{"shard1":{},"shard2":{}}}"#).unwrap();
        let t = collection_schema("books", &fields, None, Some("id"), Some(&cluster));
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
        let names: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "title", "tags"]);
        assert!(!t.columns[0].nullable);
        assert_eq!(
            t.columns[2].options.get("multiValued").map(String::as_str),
            Some("true")
        );
        assert_eq!(t.columns[2].default_value.as_deref(), Some("x"));
        assert_eq!(t.options.get("numShards").map(String::as_str), Some("2"));
        assert!(!t.options.contains_key("configSet"));
        let text = collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let b: serde_json::Value =
            serde_json::from_str(reqs(&text)[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(
            b["add-field"][1],
            json!({"name": "tags", "type": "strings", "multiValued": true, "default": "x"})
        );
    }

    #[test]
    fn update_script_parses() {
        let target = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "books".into(),
        };
        let cols: Vec<String> = ["id", "title", "tags", "_version_", "score"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let rows: Vec<Vec<Value>> = (0..501)
            .map(|i| {
                vec![
                    json!(i.to_string()),
                    json!("a\nb"),
                    json!(r#"["x","y"]"#),
                    json!(1),
                    Value::Null,
                ]
            })
            .collect();
        let text = update_script(&target, &cols, &rows).unwrap();
        let r = reqs(&text);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].path, "/solr/books/update?commit=true");
        let docs: serde_json::Value = serde_json::from_str(r[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(docs.as_array().unwrap().len(), 500);
        assert_eq!(
            docs[0],
            json!({"id": "0", "title": "a\nb", "tags": ["x", "y"]})
        );
        assert_eq!(update_script(&target, &cols, &[]).unwrap(), "");
    }

    #[test]
    fn atomic_update_script_sets_fields() {
        let target = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "books".into(),
        };
        let changes = vec![
            RowChange {
                key: vec![("id".into(), json!("1"))],
                set: vec![
                    ("title".into(), json!("O'Brien \"Bob\"")),
                    ("year".into(), Value::Null),
                    ("tags".into(), json!(r#"["x"]"#)),
                ],
                ..Default::default()
            },
            RowChange {
                key: vec![("id".into(), json!("2"))],
                set: vec![],
                ..Default::default()
            },
        ];
        let text = atomic_update_script(&target, &changes).unwrap();
        assert_eq!(
            text,
            "POST /solr/books/update?commit=true\n[\n{\"id\":\"1\",\"title\":{\"set\":\"O'Brien \\\"Bob\\\"\"},\"year\":{\"set\":null},\"tags\":{\"set\":[\"x\"]}}\n]"
        );
        let r = reqs(&text);
        assert_eq!(r.len(), 1);
        serde_json::from_str::<serde_json::Value>(r[0].body.as_deref().unwrap()).unwrap();
        let keyless = vec![RowChange {
            key: vec![("a".into(), json!(1)), ("b".into(), json!(2))],
            set: vec![("a".into(), json!(3))],
            ..Default::default()
        }];
        assert!(atomic_update_script(&target, &keyless).is_err());
    }

    #[test]
    fn typed_scripts_write_byte_vectors_as_integers() {
        use dbine_driver::{ResultColumn, VectorElement, VectorMeta};
        let target = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "v".into(),
        };
        // Typed as a describe (type only) and as a result (type and meta).
        let columns = vec![
            ResultColumn::new("id", "string"),
            ResultColumn::new("b", "knn_vector(3, BYTE)"),
            ResultColumn::new("m", "").with_vector(VectorMeta::dense(Some(3), VectorElement::I8)),
            ResultColumn::new("f", "knn_vector(3)")
                .with_vector(VectorMeta::dense(Some(3), VectorElement::F32)),
        ];
        let row = vec![
            json!("1"),
            json!([1.0, -128.0, 127.0]),
            json!("[4,5,6]"),
            json!([1.0, 0.5, 2.0]),
        ];
        let text = insert_script_typed(&target, &columns, &[row]).unwrap();
        assert!(
            text.contains(r#"{"id":"1","b":[1,-128,127],"m":[4,5,6],"f":[1.0,0.5,2.0]}"#),
            "{text}"
        );
        // A null stays out; a value Solr would truncate or wrap is refused.
        let row = vec![json!("2"), Value::Null, Value::Null, Value::Null];
        assert!(insert_script_typed(&target, &columns, &[row])
            .unwrap()
            .contains(r#"{"id":"2"}"#));
        for bad in [json!([1.5, 0, 0]), json!([200, 0, 0])] {
            let err = insert_script_typed(&target, &columns, &[vec![json!("3"), bad]])
                .unwrap_err()
                .to_string();
            assert!(err.contains("«b»"), "{err}");
        }
        // Untyped, the numbers go as they are.
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        assert!(
            update_script(&target, &names, &[vec![json!("4"), json!([1.0, 2.0, 3.0])]])
                .unwrap()
                .contains(r#""b":[1.0,2.0,3.0]"#)
        );
        // Atomic updates, typed by name.
        let changes = vec![RowChange {
            key: vec![("id".into(), json!("1"))],
            set: vec![
                ("b".into(), json!([7.0, 8.0, -9.0])),
                ("f".into(), json!([0.25, 1.0, 2.0])),
            ],
            ..Default::default()
        }];
        assert_eq!(
            atomic_update_script_typed(&target, &changes, &columns).unwrap(),
            "POST /solr/v/update?commit=true\n[\n{\"id\":\"1\",\"b\":{\"set\":[7,8,-9]},\"f\":{\"set\":[0.25,1.0,2.0]}}\n]"
        );
        let changes = vec![RowChange {
            key: vec![("id".into(), json!("1"))],
            set: vec![("b".into(), json!([0.5, 0, 0]))],
            ..Default::default()
        }];
        assert!(atomic_update_script_typed(&target, &changes, &columns).is_err());
        assert!(atomic_update_script_typed(&target, &changes, &[]).is_ok());
    }

    #[test]
    fn delete_script_by_unique_key() {
        let target = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "books".into(),
        };
        let keys = vec![
            vec![("id".into(), json!("O'Brien \"Bob\""))],
            vec![("id".into(), json!(7))],
        ];
        let text = delete_script(&target, &keys).unwrap();
        assert_eq!(
            text,
            "POST /solr/books/update?commit=true\n{\"delete\":[\"O'Brien \\\"Bob\\\"\",\"7\"]}"
        );
        let r = reqs(&text);
        assert_eq!(r.len(), 1);
        let b: serde_json::Value = serde_json::from_str(r[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(b, json!({"delete": ["O'Brien \"Bob\"", "7"]}));
        assert_eq!(delete_script(&target, &[]).unwrap(), "");
        assert!(delete_script(
            &target,
            &[vec![("a".into(), json!(1)), ("b".into(), json!(2))]]
        )
        .is_err());
        assert!(delete_script(&target, &[vec![]]).is_err());
        assert!(delete_script(&target, &[vec![("id".into(), Value::Null)]]).is_err());
    }

    fn vector_collection(ix: Option<dbine_driver::VectorIndex>) -> TableSchema {
        let col = |n: &str, t: &str| ColumnDef {
            name: n.into(),
            data_type: t.into(),
            nullable: true,
            ..Default::default()
        };
        TableSchema {
            kind: kinds::COLLECTION.into(),
            name: "docs".into(),
            columns: vec![
                col("id", "string"),
                col("emb", "knn_vector(3)"),
                col("emb2", "knn_vector(3)"),
            ],
            indexes: ix
                .map(|v| IndexDef {
                    name: "emb_idx".into(),
                    columns: vec!["emb".into()],
                    vector: Some(v),
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn vector_fields_get_their_field_types() {
        let d = designer();
        assert!(d.data_types.contains(&"knn_vector(1024)") && d.indexes);
        assert_eq!(d.vector_indexes.unwrap().metrics[0], "l2");
        let v = dbine_driver::VectorIndex {
            algorithm: Some("hnsw".into()),
            metric: Some("cosine".into()),
            params: [
                ("m".to_string(), "16".to_string()),
                ("ef_construction".to_string(), "100".to_string()),
            ]
            .into(),
        };
        let t = vector_collection(Some(v.clone()));
        let text = collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        let r = reqs(&text);
        let b: serde_json::Value = serde_json::from_str(r[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(
            b["add-field-type"],
            json!([
                {"name": "knn_vector_3_cosine_ef100_m16", "class": "solr.DenseVectorField", "vectorDimension": 3,
                 "similarityFunction": "cosine", "knnAlgorithm": "hnsw", "hnswBeamWidth": 100, "hnswMaxConnections": 16},
                {"name": "knn_vector_3", "class": "solr.DenseVectorField", "vectorDimension": 3}
            ])
        );
        // emb2 has no vector index: no HNSW graph.
        assert_eq!(
            b["add-field"],
            json!([{"name": "emb", "type": "knn_vector_3_cosine_ef100_m16"}, {"name": "emb2", "type": "knn_vector_3", "indexed": false}])
        );
        // The field types go before the fields.
        let body = r[1].body.as_deref().unwrap();
        assert!(body.find("add-field-type").unwrap() < body.find("\"add-field\"").unwrap());

        // Read back: the vector it holds, its field type, its index.
        let fields = J::parse(
            r#"{"fields":[{"name":"id","type":"string"},{"name":"emb","type":"knn_vector_3_cosine_ef100_m16"},
                {"name":"emb2","type":"knn_vector_3","indexed":false}]}"#,
        )
        .unwrap();
        let types = J::parse(&format!(r#"{{"fieldTypes":{}}}"#, b["add-field-type"])).unwrap();
        let back = collection_schema("docs", &fields, Some(&types), Some("id"), None);
        assert_eq!(back.columns[1].data_type, "knn_vector(3)");
        assert_eq!(
            back.columns[1].options.get("fieldType").map(String::as_str),
            Some("knn_vector_3_cosine_ef100_m16")
        );
        assert_eq!(back.indexes.len(), 1, "emb2 isn't indexed");
        assert_eq!(back.indexes[0].vector, Some(v));
        assert_eq!(back.indexes[0].columns, ["emb"]);
        // Not indexed is what no vector index says: no option for it.
        assert!(!back.columns[2].options.contains_key("indexed"));
        // And again: the same request.
        let again = back.clone();
        assert_eq!(
            collection_ddl(
                &again,
                DdlParts {
                    create: true,
                    ..Default::default()
                }
            )
            .unwrap(),
            text
        );

        // What can't be.
        let mut plain = vector_collection(None);
        plain.indexes.push(IndexDef {
            name: "i".into(),
            columns: vec!["id".into()],
            ..Default::default()
        });
        assert!(collection_ddl(
            &plain,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
        let mut on_text = vector_collection(Some(dbine_driver::VectorIndex::default()));
        on_text.indexes[0].columns = vec!["id".into()];
        assert!(collection_ddl(
            &on_text,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
        let mut clash = vector_collection(None);
        clash.columns[2]
            .options
            .insert("fieldType".into(), "knn_vector_3".into());
        clash.columns[2].data_type = "knn_vector(4)".into();
        assert!(collection_ddl(
            &clash,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn vector_fields_without_an_index_share_any_type_holding_them() {
        let parts = DdlParts {
            create: true,
            ..Default::default()
        };
        // emb2 names emb's field type: it holds the same vector, so it's
        // shared, and emb2 isn't indexed.
        let mut t = vector_collection(Some(dbine_driver::VectorIndex {
            metric: Some("cosine".into()),
            ..Default::default()
        }));
        t.columns[2]
            .options
            .insert("fieldType".into(), "knn_vector_3_cosine".into());
        let text = collection_ddl(&t, parts).unwrap();
        let b: serde_json::Value =
            serde_json::from_str(reqs(&text)[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(b["add-field-type"].as_array().unwrap().len(), 1);
        assert_eq!(
            b["add-field"][1],
            json!({"name": "emb2", "type": "knn_vector_3_cosine", "indexed": false})
        );
        // Not if it holds another vector.
        t.columns[2].data_type = "knn_vector(4)".into();
        assert!(collection_ddl(&t, parts).is_err());
        // «Indexado» on without a vector index: the field type's own graph.
        let mut on = vector_collection(None);
        on.columns[2]
            .options
            .insert("indexed".into(), "true".into());
        let text = collection_ddl(&on, parts).unwrap();
        assert!(
            text.contains(r#"{"name":"emb2","type":"knn_vector_3","indexed":true}"#),
            "{text}"
        );
    }

    #[test]
    fn more_than_1024_dimensions_say_which_solr_takes_them() {
        let mut t = vector_collection(None);
        t.columns[1].data_type = "knn_vector(1536)".into();
        let text = collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            text.contains("# emb: más de 1024 dimensiones. Solr las toma desde la 9.5"),
            "{text}"
        );
        // The request still parses: the note is a comment.
        assert_eq!(reqs(&text).len(), 2);
        let t = vector_collection(None);
        let text = collection_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!text.contains("1024"));
    }

    #[test]
    fn vector_values_in_scripts() {
        let target = ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "docs".into(),
        };
        let text = update_script(
            &target,
            &["id".to_string(), "emb".to_string()],
            &[vec![json!("1"), json!([0.5, -1.0, 2.25])]],
        )
        .unwrap();
        assert!(
            text.ends_with("[\n{\"id\":\"1\",\"emb\":[0.5,-1.0,2.25]}\n]"),
            "{text}"
        );
        let text = atomic_update_script(
            &target,
            &[RowChange {
                key: vec![("id".into(), json!("1"))],
                set: vec![("emb".into(), json!([1, 0, 0]))],
                ..Default::default()
            }],
        )
        .unwrap();
        assert!(
            text.contains(r#"{"id":"1","emb":{"set":[1,0,0]}}"#),
            "{text}"
        );
    }

    #[test]
    fn templates_parse() {
        for t in templates() {
            let text = t.template.replace("{name}", "x");
            for r in reqs(&text) {
                if let Some(b) = &r.body {
                    serde_json::from_str::<serde_json::Value>(b)
                        .unwrap_or_else(|e| panic!("{}: {e}", t.label));
                }
            }
        }
    }
}
