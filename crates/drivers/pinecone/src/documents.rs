//! Document indexes (API 2026-07): an index whose schema declares its
//! fields (`dense_vector`, `sparse_vector`, `string`, and the metadata's
//! `string_list`, `float`, `integer`, `boolean`), read and written with the
//! Documents API under `/namespaces/<namespace>/documents/…` on the
//! index's host, with `X-Pinecone-API-Version: 2026-07` (see
//! `route::version_for`).
//!
//! A document is a row: `_id`, `_score` when the request ranks, then its
//! fields, the schema's first and then the others it carries, each vector
//! field marked as such. The console writes these requests under their
//! index, `POST /indexes/<index>/namespaces/<namespace>/documents/search`;
//! written without the namespace, `/indexes/<index>/documents/<op>`, they
//! go to the tab's (DBine's shorthand, which the grid's scripts use).
//!
//! The browse is DBine's join of `documents/list` and `documents/fetch`, as
//! the vector indexes' is: `POST …/documents/list?fetch=true&limit=<n>`
//! (both parameters are DBine's and are taken off before the request goes).

use crate::edit::{dense_value, record_id, sparse_of, sparse_value, DELETE_BATCH, UPSERT_BATCH};
use crate::index::{
    field_type, observed_type, read_capacity, seg, without_nulls, IndexInfo, DEFAULT_NAMESPACE,
    DOC_ID, DOC_SCORE, ID,
};
use crate::rows::{dense_cell, plain, sparse_column, sparse_text, values_column};
use dbine_driver::{ColumnInfo, Error, ObjectRef, QueryOutcome, Result, ResultColumn, RowChange};
use dbine_driver_elasticsearch::json::{Obj, J};
use serde_json::Value;

/// Ids per `documents/list` page and per `documents/fetch` (Pinecone's
/// page).
pub const PAGE: usize = 100;
/// Documents per page of a fetch by filter (Pinecone takes up to 10,000).
pub const FILTER_PAGE: usize = 1_000;

/// The fields documents carry, the schema's first: `(name, column type)`.
fn field_list<'a>(info: Option<&'a IndexInfo>, docs: &[&'a J]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = info
        .map(|i| {
            i.fields()
                .into_iter()
                .map(|(k, v)| (k.to_string(), field_type(v)))
                .collect()
        })
        .unwrap_or_default();
    for d in docs {
        for (k, v) in d.as_obj().map(Vec::as_slice).unwrap_or_default() {
            if k == DOC_ID || k == DOC_SCORE || out.iter().any(|(n, _)| n == k) {
                continue;
            }
            let t = match observed_type(v) {
                "" => "string",
                t => t,
            };
            out.push((k.clone(), t.to_string()));
        }
    }
    out
}

pub fn columns(info: &IndexInfo, sample: &[J]) -> Vec<ColumnInfo> {
    let docs: Vec<&J> = sample.iter().collect();
    let mut out = vec![ColumnInfo {
        name: DOC_ID.into(),
        data_type: "string".into(),
        nullable: false,
        primary_key: true,
        auto_increment: false,
        default_value: None,
    }];
    for (name, t) in field_list(Some(info), &docs) {
        out.push(ColumnInfo {
            name,
            data_type: t,
            nullable: true,
            primary_key: false,
            auto_increment: false,
            default_value: None,
        });
    }
    out
}

/// What creating a field takes: its type's own settings, as
/// `CreateIndexSchemaField` names them.
pub fn create_field(v: &J) -> Option<J> {
    let keep: &[&str] = match v.get("type").and_then(J::as_str)? {
        "dense_vector" => &["type", "dimension", "metric", "description"],
        "sparse_vector" => &["type", "description"],
        "string" => &[
            "type",
            "description",
            "full_text_search",
            "store_text",
            "embed",
            "sparse_embed",
        ],
        _ => return None,
    };
    let o: Obj = v
        .as_obj()?
        .iter()
        .filter(|(k, x)| keep.contains(&k.as_str()) && !matches!(x, J::Null))
        .map(|(k, x)| (k.clone(), without_nulls(x)))
        .collect();
    Some(J::Obj(o))
}

pub fn definition(info: &IndexInfo) -> String {
    let raw = &info.raw;
    let mut body: Obj = vec![("name".into(), J::Str(info.name.clone()))];
    if let Some(d) = raw.get("deployment").filter(|d| d.as_obj().is_some()) {
        body.push(("deployment".into(), without_nulls(d)));
    }
    let fields: Obj = info
        .fields()
        .into_iter()
        .filter_map(|(k, v)| create_field(v).map(|f| (k.to_string(), f)))
        .collect();
    body.push((
        "schema".into(),
        J::Obj(vec![("fields".into(), J::Obj(fields))]),
    ));
    if let Some(rc) = read_capacity(raw.get("read_capacity")) {
        body.push(("read_capacity".into(), rc));
    }
    if let Some(t) = raw
        .get("tags")
        .filter(|t| t.as_obj().is_some_and(|o| !o.is_empty()))
    {
        body.push(("tags".into(), t.clone()));
    }
    if let Some(dp) = raw
        .get("deletion_protection")
        .filter(|v| !matches!(v, J::Null))
    {
        body.push(("deletion_protection".into(), dp.clone()));
    }
    format!("POST /indexes\n{}", J::Obj(body).pretty())
}

/// The documents/list path of a namespace (`""`: the default one).
pub fn namespace_path(index: &str, namespace: &str, op: &str) -> String {
    let ns = if namespace.is_empty() {
        DEFAULT_NAMESPACE
    } else {
        namespace
    };
    format!(
        "/indexes/{}/namespaces/{}/documents/{op}",
        seg(index),
        seg(ns)
    )
}

pub fn browse_query(index: &str, namespace: &str, limit: u32) -> String {
    format!(
        "POST {}?fetch=true&limit={limit}\n{{}}",
        namespace_path(index, namespace, "list")
    )
}

/// The field types of a document index's vectors: `(dense, sparse)` names.
fn vector_fields(info: Option<&IndexInfo>) -> (Vec<String>, Vec<String>) {
    let mut dense = Vec::new();
    let mut sparse = Vec::new();
    for (k, v) in info.map(IndexInfo::fields).unwrap_or_default() {
        match v.get("type").and_then(J::as_str) {
            Some("dense_vector") => dense.push(k.to_string()),
            Some("sparse_vector") => sparse.push(k.to_string()),
            _ => {}
        }
    }
    (dense, sparse)
}

pub fn push_documents(
    out: &mut QueryOutcome,
    docs: &[&J],
    info: Option<&IndexInfo>,
    max_rows: usize,
) {
    let scored = docs.iter().any(|d| d.get(DOC_SCORE).is_some());
    // The fields the documents carry: a search returns only those asked.
    let fields: Vec<(String, String)> = field_list(info, docs)
        .into_iter()
        .filter(|(n, _)| docs.iter().any(|d| d.get(n).is_some()))
        .collect();
    let (dense, sparse) = vector_fields(info);
    let mut columns = vec![plain(DOC_ID, "string")];
    if scored {
        columns.push(plain(DOC_SCORE, "float"));
    }
    for (name, t) in &fields {
        let mut c = if dense.contains(name) {
            let dims = info
                .and_then(|i| i.fields().into_iter().find(|(k, _)| k == name))
                .and_then(|(_, v)| v.get("dimension").and_then(J::as_u64))
                .and_then(|d| u32::try_from(d).ok());
            values_column(dims)
        } else if sparse.contains(name) {
            sparse_column()
        } else {
            plain(name, t)
        };
        c.name = name.clone();
        columns.push(c);
    }
    out.begin_result(columns);
    for d in docs {
        let mut row = vec![d.get(DOC_ID).map(J::cell).unwrap_or_default()];
        if scored {
            row.push(d.get(DOC_SCORE).map(J::cell).unwrap_or_default());
        }
        for (name, _) in &fields {
            row.push(match d.get(name) {
                None | Some(J::Null) => Value::Null,
                Some(v) if dense.contains(name) => dense_cell(v),
                Some(v) if sparse.contains(name) => Value::String(sparse_text(v)),
                Some(v) => v.cell(),
            });
        }
        out.push_row(row, max_rows);
    }
}

/// The id column of an index's rows: `_id` for a document index.
pub fn id_name(info: &IndexInfo) -> &'static str {
    if info.document {
        DOC_ID
    } else {
        ID
    }
}

/// A namespace's prefix in a document index's paths (`""`: the default
/// one, `__default__`).
pub fn ns_prefix(namespace: &str) -> String {
    let ns = if namespace.is_empty() {
        DEFAULT_NAMESPACE
    } else {
        namespace
    };
    format!("/namespaces/{}", seg(ns))
}

/// Documents per upsert: 1,000, or 96 on an index that embeds a field
/// (Pinecone's limits).
pub fn upsert_batch(info: &IndexInfo) -> usize {
    let embeds = info.fields().into_iter().any(|(_, f)| {
        f.get("embed").is_some_and(|e| !matches!(e, J::Null))
            || f.get("sparse_embed").is_some_and(|e| !matches!(e, J::Null))
    });
    if embeds {
        96
    } else {
        crate::transfer::LOAD_RECORDS
    }
}

/// A document as the transfers' record: `id` and every field as metadata.
pub fn record_of(doc: &J) -> J {
    let fields: Obj = doc
        .as_obj()
        .map(|o| {
            o.iter()
                .filter(|(k, _)| k != DOC_ID && k != DOC_SCORE)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    J::Obj(vec![
        ("id".into(), doc.get(DOC_ID).cloned().unwrap_or(J::Null)),
        ("metadata".into(), J::Obj(fields)),
    ])
}

/// A transfers' record as a document: `_id` and its fields (its metadata).
pub fn document_of(record: &J) -> J {
    let mut d: Obj = vec![(DOC_ID.into(), record.get("id").cloned().unwrap_or(J::Null))];
    if let Some(J::Obj(m)) = record.get("metadata") {
        d.extend(m.iter().filter(|(_, v)| !matches!(v, J::Null)).cloned());
    }
    J::Obj(d)
}

/// The document index as the schema tools see it.
pub fn table_schema(info: &IndexInfo, sample: &[J]) -> dbine_driver::TableSchema {
    use dbine_driver::{ColumnDef, IndexDef, KeyDef, VectorIndex};
    let fields = info.fields();
    let columns = columns(info, sample)
        .into_iter()
        .map(|c| {
            let declared = fields.iter().find(|(k, _)| *k == c.name).map(|(_, f)| *f);
            let mut options = std::collections::BTreeMap::new();
            if let Some(f) =
                declared.filter(|f| f.get("type").and_then(J::as_str) == Some("string"))
            {
                for k in STRING_OPTIONS {
                    if let Some(v) = f.get(k).filter(|v| !matches!(v, J::Null)) {
                        options.insert(k.to_string(), v.text());
                    }
                }
            }
            ColumnDef {
                comment: declared.and_then(|f| f.get("description")).map(J::text),
                name: c.name,
                data_type: c.data_type,
                nullable: c.nullable,
                options,
                ..Default::default()
            }
        })
        .collect();
    let indexes = info
        .fields()
        .into_iter()
        .filter_map(|(k, v)| {
            let metric = match v.get("type").and_then(J::as_str)? {
                "dense_vector" => v
                    .get("metric")
                    .and_then(J::as_str)
                    .map(crate::ddl::standard_metric),
                "sparse_vector" => Some(dbine_driver::vector::metric::IP.to_string()),
                _ => return None,
            };
            Some(IndexDef {
                name: k.to_string(),
                columns: vec![k.to_string()],
                vector: Some(VectorIndex {
                    algorithm: None,
                    metric,
                    params: Default::default(),
                }),
                ..Default::default()
            })
        })
        .collect();
    let mut options = std::collections::BTreeMap::new();
    options.insert("api".to_string(), "documents".to_string());
    let spec = match info
        .raw
        .at(&["deployment", "deployment_type"])
        .and_then(J::as_str)
    {
        Some("byoc") => "byoc",
        _ => "serverless",
    };
    options.insert("spec".into(), spec.into());
    for k in ["cloud", "region", "environment"] {
        if let Some(v) = info.raw.at(&["deployment", k]).and_then(J::as_str) {
            options.insert(k.to_string(), v.to_string());
        }
    }
    if let Some(rc) = read_capacity(info.raw.get("read_capacity")) {
        options.insert("read_capacity".into(), rc.compact());
    }
    if let Some(dp) = info.raw.get("deletion_protection").and_then(J::as_str) {
        options.insert("deletion_protection".into(), dp.into());
    }
    if let Some(t) = info
        .raw
        .get("tags")
        .filter(|t| t.as_obj().is_some_and(|o| !o.is_empty()))
    {
        options.insert("tags".into(), t.compact());
    }
    dbine_driver::TableSchema {
        kind: dbine_driver::kinds::COLLECTION.into(),
        schema: None,
        name: info.name.clone(),
        columns,
        primary_key: Some(KeyDef {
            name: None,
            columns: vec![DOC_ID.into()],
        }),
        indexes,
        options,
        ..Default::default()
    }
}

/// A string field's settings, as column options of the designer.
pub const STRING_OPTIONS: [&str; 4] = ["full_text_search", "store_text", "embed", "sparse_embed"];

/// Whether a table is a document index (the designer's `api` option).
pub fn is_table(t: &dbine_driver::TableSchema) -> bool {
    t.options.get("api").map(|a| a.trim()) == Some("documents")
}

fn opt<'a>(m: &'a std::collections::BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    m.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// The create request's body of a document index, and what to say above it.
pub fn plan(t: &dbine_driver::TableSchema) -> Result<(Obj, Vec<String>)> {
    use crate::ddl::{check_name, json_opt, metric_of, vector_type, VecKind, MAX_DIMENSION};
    let name = t.name.trim();
    check_name(name)?;
    let mut notes = Vec::new();
    let mut body: Obj = vec![("name".into(), J::Str(name.into()))];
    let o = &t.options;
    match opt(o, "spec").unwrap_or("serverless") {
        "serverless" => match (opt(o, "cloud"), opt(o, "region")) {
            (Some(c), Some(r)) => body.push((
                "deployment".into(),
                J::Obj(vec![
                    ("deployment_type".into(), J::Str("managed".into())),
                    ("cloud".into(), J::Str(c.into())),
                    ("region".into(), J::Str(r.into())),
                ]),
            )),
            (None, None) => {}
            _ => {
                return Err(Error::Query(
                    "La nube y la región de un índice de documentos van juntas: escribí las dos, o ninguna para la de Pinecone por defecto."
                        .into(),
                ))
            }
        },
        "byoc" => {
            let env = opt(o, "environment").ok_or_else(|| {
                Error::Query("Un índice BYOC necesita su entorno (environment).".into())
            })?;
            body.push((
                "deployment".into(),
                J::Obj(vec![
                    ("deployment_type".into(), J::Str("byoc".into())),
                    ("environment".into(), J::Str(env.into())),
                ]),
            ));
        }
        other => {
            return Err(Error::Query(format!(
                "Pinecone no da índices de documentos en «{other}»: son serverless o BYOC."
            )))
        }
    }
    let mut fields: Obj = Vec::new();
    let mut metadata = Vec::new();
    for c in &t.columns {
        if c.name == DOC_ID {
            continue;
        }
        let mut f: Obj = Vec::new();
        match vector_type(&c.data_type) {
            Some(v) if v.kind == VecKind::Sparse => {
                f.push(("type".into(), J::Str("sparse_vector".into())));
            }
            Some(v) => {
                let dims = v.dims.ok_or_else(|| {
                    Error::Query(format!(
                        "«{}» necesita su dimensión: vector(n), de 1 a {MAX_DIMENSION}.",
                        c.name
                    ))
                })?;
                if dims == 0 || dims > MAX_DIMENSION {
                    return Err(Error::Query(format!(
                        "Pinecone guarda vectores densos de 1 a {MAX_DIMENSION} dimensiones: «{}» tiene {dims}.",
                        c.name
                    )));
                }
                let index = t.indexes.iter().find(|i| {
                    i.vector.is_some()
                        && i.columns.first().map(String::as_str) == Some(c.name.as_str())
                });
                let metric = match index
                    .and_then(|i| i.vector.as_ref())
                    .and_then(|v| v.metric.as_deref())
                {
                    Some(m) => metric_of(m)?,
                    None => {
                        notes.push(format!(
                            "«{}» no tiene índice vectorial: queda cosine, la métrica por defecto de Pinecone.",
                            c.name
                        ));
                        "cosine"
                    }
                };
                f.push(("type".into(), J::Str("dense_vector".into())));
                f.push(("dimension".into(), J::Num(dims.into())));
                f.push(("metric".into(), J::Str(metric.into())));
            }
            None => {
                let mut settings: Obj = Vec::new();
                for k in STRING_OPTIONS {
                    if k == "store_text" {
                        if let Some(v) = opt(&c.options, k) {
                            settings.push((k.into(), J::Bool(v == "true")));
                        }
                    } else if let Some(v) = json_opt(&c.options, k)? {
                        settings.push((k.into(), J::Obj(v)));
                    }
                }
                if settings.is_empty() {
                    metadata.push(c.name.clone());
                    continue;
                }
                f.push(("type".into(), J::Str("string".into())));
                f.extend(settings);
            }
        }
        if let Some(d) = c
            .comment
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            f.push(("description".into(), J::Str(d.into())));
        }
        fields.push((c.name.clone(), J::Obj(f)));
    }
    if fields.is_empty() {
        return Err(Error::Query(
            "Un índice de documentos necesita al menos un campo en su esquema: un vector, o un texto con búsqueda de texto completo o con embed."
                .into(),
        ));
    }
    if !metadata.is_empty() {
        notes.push(format!(
            "Los campos {} no se declaran: Pinecone los guarda como metadata de cada documento, filtrable.",
            metadata.join(", ")
        ));
    }
    body.push((
        "schema".into(),
        J::Obj(vec![("fields".into(), J::Obj(fields))]),
    ));
    for k in ["read_capacity", "tags"] {
        if let Some(v) = json_opt(o, k)? {
            body.push((k.into(), J::Obj(v)));
        }
    }
    if let Some(dp) = opt(o, "deletion_protection") {
        body.push(("deletion_protection".into(), J::Str(dp.into())));
    }
    Ok((body, notes))
}

/// `DELETE` / `POST` of a document index, as `ddl::table_ddl` does a
/// vector index's.
pub fn table_ddl(t: &dbine_driver::TableSchema, parts: dbine_driver::DdlParts) -> Result<String> {
    use crate::ddl::comment;
    let name = t.name.trim();
    crate::ddl::check_name(name)?;
    let path = format!("/indexes/{}", seg(name));
    let mut out = Vec::new();
    if parts.drop {
        if opt(&t.options, "deletion_protection") == Some("enabled") {
            out.push(format!(
                "{}\nPATCH {path}\n{{\"deletion_protection\":\"disabled\"}}",
                comment(
                    "El índice tiene la protección contra borrado: se le quita antes de borrarlo."
                )
            ));
        }
        out.push(format!("DELETE {path}"));
    }
    if parts.create {
        let (body, notes) = plan(t)?;
        let mut s = String::new();
        if parts.if_exists && !parts.drop {
            s.push_str(&comment(
                "Pinecone no tiene «si no existe» para índices: si ya existe, la petición falla.",
            ));
            s.push('\n');
        }
        for n in &notes {
            s.push_str(&comment(n));
            s.push('\n');
        }
        s.push_str(&format!("POST /indexes\n{}", J::Obj(body).pretty()));
        out.push(s);
    }
    Ok(out.join("\n\n"))
}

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

fn field_of<'a>(o: &'a Obj, key: &str) -> Option<&'a J> {
    o.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Schema sync of an index that is (or becomes) a document index: one
/// `PATCH` for what Pinecone changes in place (the deletion protection,
/// the tags, the read capacity), a warning for the rest.
pub fn alter(
    old: &dbine_driver::TableSchema,
    new: &dbine_driver::TableSchema,
    out: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let name = new.name.trim();
    match (is_table(old), is_table(new)) {
        (false, true) => {
            warnings.push(format!(
                "{name}: un índice de vectores no pasa a ser de documentos en el mismo índice: Pinecone lo convierte en uno nuevo (POST /indexes/{name}/convert, con el esquema de campos), y su job se ve en Programadas. Se deja como está."
            ));
            return Ok(());
        }
        (true, false) => {
            warnings.push(format!(
                "{name}: Pinecone no convierte un índice de documentos en uno de vectores: hay que crear el nuevo y copiar sus registros. Se deja como está."
            ));
            return Ok(());
        }
        _ => {}
    }
    let ((ob, _), (nb, _)) = (plan(old)?, plan(new)?);
    let differs = |k: &str| field_of(&ob, k).map(canonical) != field_of(&nb, k).map(canonical);
    let recreate = |what: &str| {
        format!("{name}: {what} no cambia en un índice que ya existe; hay que crearlo de nuevo y volver a cargar sus registros. Se deja como está.")
    };
    if differs("deployment") {
        warnings.push(recreate("dónde corre el índice"));
    }
    if differs("schema") {
        warnings.push(recreate("el esquema de campos declarados"));
    }
    let mut patch: Obj = Vec::new();
    if differs("deletion_protection") {
        patch.push((
            "deletion_protection".into(),
            field_of(&nb, "deletion_protection")
                .cloned()
                .unwrap_or(J::Str("disabled".into())),
        ));
    }
    if differs("tags") {
        let empty = Vec::new();
        let ot = field_of(&ob, "tags").and_then(J::as_obj).unwrap_or(&empty);
        let nt = field_of(&nb, "tags").and_then(J::as_obj).unwrap_or(&empty);
        let mut tags: Obj = ot
            .iter()
            .filter(|(k, _)| !nt.iter().any(|(n, _)| n == k))
            .map(|(k, _)| (k.clone(), J::Str(String::new())))
            .collect();
        tags.extend(nt.iter().cloned());
        patch.push(("tags".into(), J::Obj(tags)));
    }
    if differs("read_capacity") {
        patch.push((
            "read_capacity".into(),
            field_of(&nb, "read_capacity")
                .cloned()
                .unwrap_or_else(|| J::Obj(vec![("mode".into(), J::Str("OnDemand".into()))])),
        ));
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

/// Whether the grid's changes are a document index's: keyed by `_id`.
pub fn changes_by_doc_id(changes: &[RowChange]) -> bool {
    changes
        .first()
        .is_some_and(|c| c.key.iter().any(|(k, _)| k == DOC_ID))
}

/// Whether the grid's columns are a document index's: its key is `_id`.
pub fn keyed_by_doc_id(columns: &[String]) -> bool {
    columns.iter().any(|c| c == DOC_ID) && !columns.iter().any(|c| c == ID)
}

/// A field's value as a document takes it (`None`: null).
fn field_value(name: &str, v: &Value, ty: Option<&ResultColumn>) -> Result<Option<J>> {
    if v.is_null() {
        return Ok(None);
    }
    let t = ty
        .map(|c| c.type_name.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let vector = ty.and_then(|c| c.vector.as_ref());
    if vector.is_some_and(|m| m.sparse) || t.starts_with("sparse") {
        return sparse_value(name, v);
    }
    if vector.is_some() || t.starts_with("vector") {
        return dense_value(name, v);
    }
    Ok(Some(match v {
        // A list shows as its JSON text in the grid.
        Value::String(s) if t == "list" || (t.is_empty() && s.trim_start().starts_with('[')) => {
            match J::parse(s.trim()) {
                Ok(a @ J::Arr(_)) => a,
                _ => J::Str(s.clone()),
            }
        }
        Value::Object(_) => match sparse_of(&J::from_cell(v)) {
            Some(sp) => sp,
            None => J::Str(J::from_cell(v).compact()),
        },
        other => J::from_cell(other),
    }))
}

fn request(index: &str, op: &str, body: J) -> String {
    format!(
        "POST /indexes/{}/documents/{op}\n{}",
        seg(index),
        body.pretty()
    )
}

pub fn insert_script(
    target: &ObjectRef,
    columns: &[String],
    types: &[ResultColumn],
    rows: &[Vec<Value>],
) -> Result<String> {
    let mut batches = Vec::new();
    for chunk in rows.chunks(UPSERT_BATCH) {
        let mut docs = Vec::new();
        for row in chunk {
            let mut doc: Obj = Vec::new();
            let mut id = None;
            for (c, v) in columns.iter().zip(row) {
                if c == DOC_ID {
                    if !v.is_null() {
                        id = Some(record_id(v)?);
                    }
                    continue;
                }
                if c == DOC_SCORE {
                    continue;
                }
                if let Some(x) = field_value(c, v, types.iter().find(|t| &t.name == c))? {
                    doc.push((c.clone(), x));
                }
            }
            let id = id.unwrap_or_else(|| J::Str(uuid::Uuid::new_v4().to_string()));
            doc.insert(0, (DOC_ID.into(), id));
            docs.push(J::Obj(doc));
        }
        batches.push(request(
            &target.name,
            "upsert",
            J::Obj(vec![("documents".into(), J::Arr(docs))]),
        ));
    }
    Ok(batches.join("\n\n"))
}

fn key_id(key: &[(String, Value)]) -> Result<J> {
    match key {
        [(k, v)] if k == DOC_ID => record_id(v),
        _ => Err(Error::Query(
            "Un documento de Pinecone se identifica por su _id: la fila tiene que tenerlo.".into(),
        )),
    }
}

pub fn update_script(
    target: &ObjectRef,
    changes: &[RowChange],
    types: &[ResultColumn],
) -> Result<String> {
    let mut docs = Vec::new();
    for ch in changes {
        let mut doc: Obj = vec![(DOC_ID.into(), key_id(&ch.key)?)];
        let mut removed = Vec::new();
        for (c, v) in &ch.set {
            if c == DOC_ID {
                return Err(Error::Query(
                    "Pinecone no cambia el _id de un documento: se escribe uno nuevo con ese _id y se borra el viejo."
                        .into(),
                ));
            }
            match field_value(c, v, types.iter().find(|t| &t.name == c))? {
                Some(x) => doc.push((c.clone(), x)),
                None => removed.push(J::Str(c.clone())),
            }
        }
        if !removed.is_empty() {
            doc.push(("_remove_fields".into(), J::Arr(removed)));
        }
        docs.push(J::Obj(doc));
    }
    Ok(request(
        &target.name,
        "update",
        J::Obj(vec![("documents".into(), J::Arr(docs))]),
    ))
}

pub fn delete_script(target: &ObjectRef, keys: &[Vec<(String, Value)>]) -> Result<String> {
    let ids: Vec<J> = keys.iter().map(|k| key_id(k)).collect::<Result<_>>()?;
    Ok(ids
        .chunks(DELETE_BATCH)
        .map(|c| {
            request(
                &target.name,
                "delete",
                J::Obj(vec![("ids".into(), J::Arr(c.to_vec()))]),
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n"))
}

impl crate::PineconeSession {
    /// One page of document ids of a namespace path (`/namespaces/<ns>`),
    /// and the next page's token.
    pub(crate) async fn list_documents(
        &self,
        info: &IndexInfo,
        prefix: &str,
        body: &Obj,
        limit: usize,
        token: Option<&str>,
    ) -> Result<(Vec<J>, Option<String>)> {
        let mut b: Obj = body
            .iter()
            .filter(|(k, _)| k != "limit" && k != "pagination_token")
            .cloned()
            .collect();
        b.push(("limit".into(), J::Num(limit.clamp(1, PAGE).into())));
        if let Some(t) = token {
            b.push(("pagination_token".into(), J::Str(t.into())));
        }
        let answer = self
            .data_call(
                info,
                "POST",
                &format!("{prefix}/documents/list"),
                Some(&J::Obj(b).compact()),
            )
            .await?;
        let ids = answer
            .get("documents")
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|d| d.get(DOC_ID).cloned())
            .collect();
        Ok((ids, crate::backup::next_token(&answer)))
    }

    /// The documents of `ids`, in that order.
    pub(crate) async fn fetch_documents(
        &self,
        info: &IndexInfo,
        prefix: &str,
        ids: &[J],
    ) -> Result<Vec<J>> {
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(PAGE) {
            let body = J::Obj(vec![("ids".into(), J::Arr(chunk.to_vec()))]).compact();
            let answer = self
                .data_call(
                    info,
                    "POST",
                    &format!("{prefix}/documents/fetch"),
                    Some(&body),
                )
                .await?;
            let got = answer.get("documents").and_then(J::as_obj);
            for id in chunk {
                let key = id.text();
                if let Some((_, d)) = got.and_then(|g| g.iter().find(|(k, _)| *k == key)) {
                    out.push(d.clone());
                }
            }
        }
        Ok(out)
    }

    /// Up to `limit` documents of a namespace, listed in order and fetched:
    /// what `POST …/documents/list?fetch=true` runs.
    pub(crate) async fn read_documents(
        &self,
        info: &IndexInfo,
        prefix: &str,
        body: &Obj,
        limit: usize,
    ) -> Result<Vec<J>> {
        let mut docs = Vec::new();
        let mut token: Option<String> = None;
        while docs.len() < limit {
            let (ids, next) = self
                .list_documents(info, prefix, body, limit - docs.len(), token.as_deref())
                .await?;
            if ids.is_empty() {
                break;
            }
            docs.extend(self.fetch_documents(info, prefix, &ids).await?);
            token = next;
            if token.is_none() {
                break;
            }
        }
        docs.truncate(limit);
        Ok(docs)
    }

    pub(crate) async fn list_and_fetch_documents(
        &self,
        info: &IndexInfo,
        routed: &crate::route::Routed,
        limit: usize,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let only = routed.path_only().trim_end_matches('/');
        let prefix = only.strip_suffix("/documents/list").unwrap_or(only);
        let body = match routed
            .body
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
        {
            None => Vec::new(),
            Some(b) => match J::parse(b) {
                Ok(J::Obj(o)) => o,
                _ => {
                    return Err(Error::Query(
                        "El cuerpo de documents/list tiene que ser un objeto JSON.".into(),
                    ))
                }
            },
        };
        let docs = self.read_documents(info, prefix, &body, limit).await?;
        let refs: Vec<&J> = docs.iter().collect();
        push_documents(out, &refs, Some(info), max_rows);
        Ok(())
    }

    /// Every document of the tab's namespace (that passes `filter`, a
    /// Pinecone metadata filter), a page at a time, as the transfers'
    /// records.
    pub(crate) async fn scan_documents(
        &self,
        info: &IndexInfo,
        filter: Option<&J>,
        mut each: impl FnMut(Vec<J>) -> Result<()>,
    ) -> Result<()> {
        let prefix = ns_prefix(&self.namespace);
        let mut token: Option<String> = None;
        loop {
            let (docs, next) = match filter {
                None => {
                    let (ids, next) = self
                        .list_documents(info, &prefix, &Vec::new(), PAGE, token.as_deref())
                        .await?;
                    (self.fetch_documents(info, &prefix, &ids).await?, next)
                }
                Some(f) => {
                    let mut body: Obj = vec![
                        ("filter".into(), f.clone()),
                        ("limit".into(), J::Num(FILTER_PAGE.into())),
                    ];
                    if let Some(t) = &token {
                        body.push(("pagination_token".into(), J::Str(t.clone())));
                    }
                    let answer = self
                        .data_call(
                            info,
                            "POST",
                            &format!("{prefix}/documents/fetch"),
                            Some(&J::Obj(body).compact()),
                        )
                        .await?;
                    let docs = answer
                        .get("documents")
                        .and_then(J::as_obj)
                        .map(|m| m.iter().map(|(_, d)| d.clone()).collect())
                        .unwrap_or_default();
                    (docs, crate::backup::next_token(&answer))
                }
            };
            let empty = docs.is_empty();
            each(docs.iter().map(record_of).collect())?;
            match next {
                Some(t) if !empty => token = Some(t),
                _ => return Ok(()),
            }
        }
    }

    /// The documents among `ids`, as the transfers' records.
    pub(crate) async fn existing_documents(
        &self,
        info: &IndexInfo,
        ids: &[String],
    ) -> Result<Vec<J>> {
        let ids: Vec<J> = ids.iter().map(|i| J::Str(i.clone())).collect();
        Ok(self
            .fetch_documents(info, &ns_prefix(&self.namespace), &ids)
            .await?
            .iter()
            .map(record_of)
            .collect())
    }

    /// Upserts the transfers' records as documents.
    pub(crate) async fn upsert_documents(&self, info: &IndexInfo, records: Vec<J>) -> Result<()> {
        let docs: Vec<J> = records.iter().map(document_of).collect();
        let body = J::Obj(vec![("documents".into(), J::Arr(docs))]).compact();
        self.data_call(
            info,
            "POST",
            &format!("{}/documents/upsert", ns_prefix(&self.namespace)),
            Some(&body),
        )
        .await?;
        Ok(())
    }

    /// The first documents of the tab's namespace, for the columns.
    pub(crate) async fn document_sample(&self, info: &IndexInfo) -> Result<Vec<J>> {
        let ns = if self.namespace.is_empty() {
            DEFAULT_NAMESPACE
        } else {
            self.namespace.as_str()
        };
        self.read_documents(
            info,
            &format!("/namespaces/{}", seg(ns)),
            &Vec::new(),
            crate::SAMPLE,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::kinds;
    use serde_json::json;

    fn j(s: &str) -> J {
        J::parse(s).unwrap()
    }

    pub const DOCS: &str = r#"{"name":"articles","host":"articles-1.svc.pinecone.io","status":{"ready":true,"state":"Ready"},
      "deployment":{"deployment_type":"managed","cloud":"aws","region":"us-east-1"},
      "read_capacity":{"mode":"OnDemand","status":{"state":"Ready"}},
      "schema":{"fields":{
        "embedding":{"type":"dense_vector","dimension":3,"metric":"cosine","description":"title + body"},
        "keywords":{"type":"sparse_vector"},
        "body":{"type":"string","full_text_search":{"language":"en"},"store_text":true},
        "tags":{"type":"string_list"},"year":{"type":"float"},"draft":{"type":"boolean"}}},
      "tags":{"team":"search"},"deletion_protection":"enabled"}"#;

    fn info() -> IndexInfo {
        IndexInfo::parse(&j(DOCS))
    }

    fn target() -> ObjectRef {
        ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: "articles".into(),
        }
    }

    #[test]
    fn the_schema_tools_see_its_fields_and_vector_indexes() {
        let t = table_schema(&info(), &[]);
        assert_eq!(t.name, "articles");
        assert_eq!(t.kind, kinds::COLLECTION);
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["_id"]);
        assert_eq!(t.columns[1].name, "embedding");
        assert_eq!(t.columns[1].data_type, "vector(3)");
        let vectors: Vec<(&str, Option<&str>)> = t
            .indexes
            .iter()
            .filter_map(|i| {
                i.vector
                    .as_ref()
                    .map(|v| (i.name.as_str(), v.metric.as_deref()))
            })
            .collect();
        assert_eq!(
            vectors,
            [("embedding", Some("cosine")), ("keywords", Some("ip"))]
        );
        assert_eq!(t.options.get("api").map(String::as_str), Some("documents"));
        assert_eq!(
            t.options.get("deletion_protection").map(String::as_str),
            Some("enabled")
        );
        assert_eq!(id_name(&info()), "_id");
        assert_eq!(upsert_batch(&info()), 1000);
        // A document and the transfers' record are the same thing.
        let d = j(r#"{"_id":"a","embedding":[1,0,0],"body":"x"}"#);
        assert_eq!(
            record_of(&d).compact(),
            r#"{"id":"a","metadata":{"embedding":[1,0,0],"body":"x"}}"#
        );
        assert_eq!(document_of(&record_of(&d)).compact(), d.compact());
    }

    #[test]
    fn a_document_index_is_told_from_a_legacy_one_by_its_schema() {
        assert!(info().document);
        // A legacy vector index described by 2026-07: the reserved fields.
        let legacy = j(
            r#"{"name":"m","host":"h","status":{"ready":true,"state":"Ready"},"deployment":{"deployment_type":"managed","cloud":"aws","region":"us-east-1"},
          "schema":{"fields":{"_values":{"type":"dense_vector","dimension":3,"metric":"cosine"},"_sparse_values":{"type":"sparse_vector"},"genre":{"filterable":true}}}}"#,
        );
        assert!(!IndexInfo::parse(&legacy).document);
        let integrated = j(
            r#"{"name":"m","host":"h","status":{"ready":true},"schema":{"fields":{"chunk":{"type":"semantic_text","model":"llama-text-embed-v2"}}}}"#,
        );
        assert!(!IndexInfo::parse(&integrated).document);
        // The 2026-04 shape never is.
        let old = j(
            r#"{"name":"m","host":"h","dimension":3,"metric":"cosine","spec":{"serverless":{"schema":{"fields":{"genre":{"filterable":true}}}}},"status":{"ready":true}}"#,
        );
        assert!(!IndexInfo::parse(&old).document);
    }

    #[test]
    fn its_columns_are_the_id_the_schemas_fields_and_the_others_seen() {
        let sample = [j(
            r#"{"_id":"a","body":"hi","year":2020,"note":"extra","embedding":[1,0,0]}"#,
        )];
        let got: Vec<(String, String, bool)> = columns(&info(), &sample)
            .into_iter()
            .map(|c| (c.name, c.data_type, c.primary_key))
            .collect();
        let want: Vec<(String, String, bool)> = [
            ("_id", "string", true),
            ("embedding", "vector(3)", false),
            ("keywords", "sparse_vector", false),
            ("body", "string", false),
            ("tags", "list", false),
            ("year", "number", false),
            ("draft", "boolean", false),
            ("note", "string", false),
        ]
        .iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), *c))
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn the_definition_creates_it_again_with_api_2026_07s_request() {
        let text = definition(&info());
        let (line, body) = text.split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes");
        // Only what creating takes: the vectors and the text fields (the
        // metadata's fields are typed by what's written).
        assert_eq!(
            j(body).compact(),
            r#"{"name":"articles","deployment":{"deployment_type":"managed","cloud":"aws","region":"us-east-1"},"schema":{"fields":{"embedding":{"type":"dense_vector","dimension":3,"metric":"cosine","description":"title + body"},"keywords":{"type":"sparse_vector"},"body":{"type":"string","full_text_search":{"language":"en"},"store_text":true}}},"tags":{"team":"search"},"deletion_protection":"enabled"}"#
        );
    }

    #[test]
    fn the_browse_lists_and_fetches_in_the_tabs_namespace() {
        assert_eq!(
            browse_query("articles", "en", 500),
            "POST /indexes/articles/namespaces/en/documents/list?fetch=true&limit=500\n{}"
        );
        assert_eq!(
            browse_query("articles", "", 100),
            "POST /indexes/articles/namespaces/__default__/documents/list?fetch=true&limit=100\n{}"
        );
    }

    #[test]
    fn documents_as_rows() {
        let a = j(
            r#"{"_id":"a","_score":0.9,"body":"hi","embedding":[1,0,0],"keywords":{"indices":[2],"values":[0.5]},"tags":["x"]}"#,
        );
        let b = j(r#"{"_id":"b","_score":0.5,"year":2021,"extra":true}"#);
        let mut out = QueryOutcome::default();
        push_documents(&mut out, &[&a, &b], Some(&info()), 100);
        let r = &out.results[0];
        let names: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "_id",
                "_score",
                "embedding",
                "keywords",
                "body",
                "tags",
                "year",
                "extra"
            ]
        );
        let emb = &r.columns[2];
        assert_eq!(emb.type_name, "vector(3)");
        assert!(!emb.vector.as_ref().unwrap().sparse);
        assert_eq!(emb.vector.as_ref().unwrap().dims, Some(3));
        assert!(r.columns[3].vector.as_ref().unwrap().sparse);
        assert!(r.columns[4].vector.is_none());
        assert_eq!(r.rows[0][0], json!("a"));
        assert_eq!(r.rows[0][2], json!("[1,0,0]"));
        assert_eq!(r.rows[0][3], json!(r#"{"indices":[2],"values":[0.5]}"#));
        assert_eq!(r.rows[1][6], json!(2021));
        assert_eq!(r.rows[1][2], Value::Null);
        // Without the schema (no description at hand), what the documents carry.
        let mut out = QueryOutcome::default();
        push_documents(&mut out, &[&b], None, 100);
        let names: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["_id", "_score", "year", "extra"]);
    }

    fn vector_type(name: &str, dims: Option<u32>, sparse: bool) -> ResultColumn {
        ResultColumn {
            name: name.into(),
            type_name: if sparse {
                "sparse_vector".into()
            } else {
                "vector(3)".into()
            },
            vector: Some(if sparse {
                dbine_driver::VectorMeta::sparse(None, dbine_driver::VectorElement::F32)
            } else {
                dbine_driver::VectorMeta::dense(dims, dbine_driver::VectorElement::F32)
            }),
        }
    }

    #[test]
    fn the_grids_scripts_write_documents() {
        let cols: Vec<String> = ["_id", "body", "embedding", "keywords", "tags"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(keyed_by_doc_id(&cols));
        assert!(!keyed_by_doc_id(&["id".to_string(), "_id".to_string()]));
        let types = vec![
            vector_type("embedding", Some(3), false),
            vector_type("keywords", None, true),
        ];
        let s = insert_script(
            &target(),
            &cols,
            &types,
            &[vec![
                json!("a"),
                json!("hi"),
                json!("[1, 0, 0]"),
                json!(r#"{"indices":[2],"values":[0.5]}"#),
                json!(r#"["x","y"]"#),
            ]],
        )
        .unwrap();
        let (line, body) = s.split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/articles/documents/upsert");
        assert_eq!(
            j(body).compact(),
            r#"{"documents":[{"_id":"a","body":"hi","embedding":[1,0,0],"keywords":{"indices":[2],"values":[0.5]},"tags":["x","y"]}]}"#
        );
        // Without an id, a new UUID.
        let s = insert_script(&target(), &["body".to_string()], &[], &[vec![json!("x")]]).unwrap();
        let id = j(s.split_once('\n').unwrap().1)
            .at(&["documents"])
            .and_then(|d| d.as_arr().map(|a| a[0].get("_id").map(J::text)))
            .flatten()
            .unwrap();
        assert_eq!(id.len(), 36);

        let s = update_script(
            &target(),
            &[RowChange {
                key: vec![("_id".into(), json!("a"))],
                set: vec![
                    ("body".into(), json!("new")),
                    ("tags".into(), Value::Null),
                    ("embedding".into(), json!([0, 1, 0])),
                ],
                row: vec![],
            }],
            &types,
        )
        .unwrap();
        let (line, body) = s.split_once('\n').unwrap();
        assert_eq!(line, "POST /indexes/articles/documents/update");
        assert_eq!(
            j(body).compact(),
            r#"{"documents":[{"_id":"a","body":"new","embedding":[0,1,0],"_remove_fields":["tags"]}]}"#
        );
        let s = delete_script(
            &target(),
            &[
                vec![("_id".into(), json!("a"))],
                vec![("_id".into(), json!("b"))],
            ],
        )
        .unwrap();
        assert_eq!(
            s,
            "POST /indexes/articles/documents/delete\n{\n  \"ids\": [\n    \"a\",\n    \"b\"\n  ]\n}"
        );
        // The id can't be changed, and a key that isn't the id is refused.
        assert!(update_script(
            &target(),
            &[RowChange {
                key: vec![("_id".into(), json!("a"))],
                set: vec![("_id".into(), json!("b"))],
                row: vec![],
            }],
            &[],
        )
        .is_err());
        assert!(delete_script(&target(), &[vec![("body".into(), json!("x"))]]).is_err());
    }

    /// A project with a legacy vector index and a document index, which
    /// API 2026-07 tells apart.
    async fn stand_in() -> crate::mock::Mock {
        crate::mock::serve(|host, r| {
            let ok = |b: String| (200, b);
            let doc = DOCS.replace("articles-1.svc.pinecone.io", host);
            let path = r.path.split('?').next().unwrap_or_default();
            match (r.method.as_str(), path, r.version.as_str()) {
                ("GET", "/indexes", "2026-07") => ok(format!(
                    r#"{{"indexes":[{{"name":"movies","host":"{host}","status":{{"ready":true,"state":"Ready"}},"deployment":{{"deployment_type":"managed","cloud":"aws","region":"us-east-1"}},"schema":{{"fields":{{"_values":{{"type":"dense_vector","dimension":3,"metric":"cosine"}},"_sparse_values":{{"type":"sparse_vector"}}}}}}}},{doc}]}}"#
                )),
                ("GET", "/indexes", _) => ok(format!(
                    r#"{{"indexes":[{},{{"name":"articles","host":"{host}","status":{{"ready":true,"state":"Ready"}}}}]}}"#,
                    crate::mock::serverless("movies", host)
                )),
                ("GET", "/indexes/articles", "2026-07") => ok(doc),
                ("POST", "/indexes", "2026-07") => ok(doc),
                ("POST", p, "2026-07") if p.ends_with("/documents/list") => {
                    ok(r#"{"documents":[{"_id":"a"},{"_id":"b"}],"namespace":"x","usage":{"read_units":1}}"#.into())
                }
                ("POST", p, "2026-07") if p.ends_with("/documents/fetch") => ok(
                    r#"{"documents":{"a":{"_id":"a","body":"hi","embedding":[1,0,0]},"b":{"_id":"b","year":2021}},"namespace":"x","usage":{"read_units":1}}"#.into(),
                ),
                ("POST", p, "2026-07") if p.ends_with("/documents/search") => ok(
                    r#"{"matches":[{"_id":"a","_score":0.9,"body":"hi"}],"namespace":"en","usage":{"read_units":1}}"#.into(),
                ),
                ("POST", p, "2026-07") if p.ends_with("/documents/upsert") => {
                    ok(r#"{"upserted_count":1}"#.into())
                }
                _ => (404, r#"{"error":{"code":"NOT_FOUND","message":"not here"},"status":404}"#.into()),
            }
        })
        .await
    }

    fn obj(name: &str) -> ObjectRef {
        ObjectRef {
            kind: kinds::COLLECTION.into(),
            schema: None,
            name: name.into(),
        }
    }

    #[tokio::test]
    async fn the_session_reads_a_document_index_with_api_2026_07() {
        use dbine_driver::Session;
        let m = stand_in().await;
        let mut s: Box<dyn Session> = Box::new(m.session(false, None).await);
        let names: Vec<String> = s
            .list_objects()
            .await
            .unwrap()
            .into_iter()
            .map(|o| o.name)
            .collect();
        assert_eq!(names, ["articles", "movies"]);
        let cols: Vec<String> = s
            .columns(&obj("articles"))
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(cols[..3], ["_id", "embedding", "keywords"]);
        // The legacy one stays as it was.
        let legacy: Vec<String> = s
            .columns(&obj("movies"))
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert!(!legacy.contains(&"_id".to_string()), "{legacy:?}");
        let def = s.definition(&obj("articles")).await.unwrap().unwrap();
        assert!(
            def.starts_with("POST /indexes\n") && def.contains("\"schema\""),
            "{def}"
        );

        let browse = s.browse_query(&obj("articles"), 50);
        assert!(browse.contains("/documents/list?fetch=true"), "{browse}");
        let mut out = QueryOutcome::default();
        s.execute(&browse, 50, &mut out).await.unwrap();
        let r = out.results.last().unwrap();
        let names: Vec<&str> = r.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["_id", "embedding", "body", "year"]);
        assert_eq!(r.rows.len(), 2);
        // The columns' sample listed first, then the browse.
        let list = m.sent("POST", "/namespaces/__default__/documents/list");
        assert_eq!(list.len(), 2);
        // DBine's parameters stay home; the page goes in the body.
        let last = list.last().unwrap();
        assert_eq!(last.path, "/namespaces/__default__/documents/list");
        assert_eq!(last.body, r#"{"limit":50}"#);
        assert_eq!(last.version, "2026-07");
        let fetch = m.sent("POST", "/namespaces/__default__/documents/fetch");
        assert_eq!(fetch.last().unwrap().body, r#"{"ids":["a","b"]}"#);

        // The console: the shorthand goes to the tab's namespace.
        let mut s: Box<dyn Session> = Box::new(m.session(false, Some("en")).await);
        let mut out = QueryOutcome::default();
        s.execute(
            "POST /indexes/articles/documents/search\n{\"score_by\":[{\"type\":\"text\",\"field\":\"body\",\"query\":\"hi\"}],\"top_k\":3,\"include_fields\":[\"*\"]}",
            50,
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(m.sent("POST", "/namespaces/en/documents/search").len(), 1);
        let names: Vec<&str> = out.results[0]
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(names, ["_id", "_score", "body"]);
        // Creating and describing a document index go with 2026-07 too.
        let mut out = QueryOutcome::default();
        s.execute(&def, 10, &mut out).await.unwrap();
        s.execute("GET /indexes/articles", 10, &mut out)
            .await
            .unwrap();
        assert!(m
            .sent("POST", "/indexes")
            .iter()
            .all(|r| r.version == "2026-07"));
        assert!(m
            .sent("GET", "/indexes/articles")
            .iter()
            .any(|r| r.version == "2026-07"));
        // An upsert in the grid's form.
        let script = crate::drivers()[0]
            .insert_script(
                &obj("articles"),
                &["_id".into(), "body".into()],
                &[vec![json!("c"), json!("x")]],
            )
            .unwrap();
        let mut out = QueryOutcome::default();
        s.execute(&script, 10, &mut out).await.unwrap();
        assert_eq!(m.sent("POST", "/namespaces/en/documents/upsert").len(), 1);

        // Read-only: the searches, fetches and lists, not the writes.
        let mut ro: Box<dyn Session> = Box::new(m.session(true, Some("en")).await);
        let mut out = QueryOutcome::default();
        ro.execute(
            "POST /indexes/articles/namespaces/en/documents/fetch\n{\"ids\":[\"a\"]}",
            10,
            &mut out,
        )
        .await
        .unwrap();
        ro.execute("POST /indexes/articles/documents/list\n{}", 10, &mut out)
            .await
            .unwrap();
        assert!(ro.execute(&script, 10, &mut out).await.is_err());
    }

    fn ddl_of(t: &dbine_driver::TableSchema) -> String {
        crate::drivers()[0]
            .table_ddl(
                t,
                dbine_driver::DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap()
    }

    fn body_of(script: &str) -> J {
        let at = script.find("POST /indexes\n").expect(script);
        j(&script[at + "POST /indexes\n".len()..])
    }

    #[test]
    fn the_schema_read_back_writes_the_same_index() {
        // database_schema → table_ddl gives the request that made it.
        let t = table_schema(&info(), &[]);
        let made = ddl_of(&t);
        let want = definition(&info());
        assert_eq!(body_of(&made).compact(), body_of(&want).compact(), "{made}");
        // The metadata fields aren't declared: a note says so.
        assert!(made.contains("tags, year, draft"), "{made}");
        assert_eq!(
            t.options.get("spec").map(String::as_str),
            Some("serverless")
        );
    }

    #[test]
    fn the_designer_makes_a_document_index() {
        use dbine_driver::{ColumnDef, IndexDef, TableSchema, VectorIndex};
        let d = crate::drivers().remove(0);
        let api = d
            .designer()
            .unwrap()
            .table_options
            .into_iter()
            .find(|f| f.key == "api")
            .expect("the api option");
        assert_eq!(api.default, "vectors");
        let col = |n: &str, t: &str, o: &[(&str, &str)]| ColumnDef {
            name: n.into(),
            data_type: t.into(),
            options: o
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        };
        let mut t = TableSchema {
            kind: kinds::COLLECTION.into(),
            name: "docs".into(),
            columns: vec![
                col("_id", "string", &[]),
                col("embedding", "vector(8)", &[]),
                col(
                    "title",
                    "string",
                    &[
                        ("full_text_search", r#"{"language":"es"}"#),
                        ("store_text", "true"),
                    ],
                ),
                col("genre", "string", &[]),
            ],
            indexes: vec![IndexDef {
                name: "embedding".into(),
                columns: vec!["embedding".into()],
                vector: Some(VectorIndex {
                    algorithm: None,
                    metric: Some("l2".into()),
                    params: Default::default(),
                }),
                ..Default::default()
            }],
            options: [
                ("api", "documents"),
                ("cloud", "gcp"),
                ("region", "us-central1"),
                ("deletion_protection", "enabled"),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Default::default()
        };
        let script = ddl_of(&t);
        assert_eq!(
            body_of(&script).compact(),
            r#"{"name":"docs","deployment":{"deployment_type":"managed","cloud":"gcp","region":"us-central1"},"schema":{"fields":{"embedding":{"type":"dense_vector","dimension":8,"metric":"euclidean"},"title":{"type":"string","full_text_search":{"language":"es"},"store_text":true}}},"deletion_protection":"enabled"}"#
        );
        // A dense vector without its index takes cosine, said.
        t.indexes.clear();
        let script = ddl_of(&t);
        assert!(body_of(&script).compact().contains(r#""metric":"cosine""#));
        assert!(script.contains("cosine"), "{script}");
        // What Pinecone can't make is refused with its reason.
        for (opts, cols) in [
            (
                vec![("api", "documents"), ("spec", "pod")],
                t.columns.clone(),
            ),
            (
                vec![("api", "documents")],
                vec![col("genre", "string", &[])],
            ),
            (vec![("api", "documents")], vec![col("v", "vector", &[])]),
        ] {
            let bad = TableSchema {
                options: opts
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
                columns: cols,
                ..t.clone()
            };
            assert!(
                d.table_ddl(
                    &bad,
                    dbine_driver::DdlParts {
                        create: true,
                        ..Default::default()
                    }
                )
                .is_err(),
                "{opts:?}"
            );
        }
    }

    #[test]
    fn schema_sync_changes_in_place_what_pinecone_does_and_warns_of_the_rest() {
        use dbine_driver::TableChange;
        let d = crate::drivers().remove(0);
        let old = table_schema(&info(), &[]);
        let mut new = old.clone();
        new.options
            .insert("deletion_protection".into(), "disabled".into());
        new.options
            .insert("tags".into(), r#"{"owner":"ana"}"#.into());
        let s = d
            .sync_script(&[TableChange::Alter {
                old: old.clone(),
                new: new.clone(),
            }])
            .unwrap();
        assert_eq!(s.statements.len(), 1, "{s:?}");
        let (line, body) = s.statements[0].split_once('\n').unwrap();
        assert_eq!(line, "PATCH /indexes/articles");
        assert_eq!(
            j(body).compact(),
            r#"{"deletion_protection":"disabled","tags":{"team":"","owner":"ana"}}"#
        );
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        // A declared field changed: the index is made again, with a warning.
        let mut grown = old.clone();
        grown.columns[1].data_type = "vector(4)".into();
        let s = d
            .sync_script(&[TableChange::Alter {
                old: old.clone(),
                new: grown,
            }])
            .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("articles"), "{:?}", s.warnings);
        // A new metadata field needs nothing.
        let mut more = old.clone();
        more.columns.push(dbine_driver::ColumnDef {
            name: "author".into(),
            data_type: "string".into(),
            ..Default::default()
        });
        let s = d
            .sync_script(&[TableChange::Alter {
                old: old.clone(),
                new: more,
            }])
            .unwrap();
        assert!(s.statements.is_empty() && s.warnings.is_empty(), "{s:?}");
        // A vector index into a document index: Pinecone converts it into a new one.
        let mut legacy = old.clone();
        legacy.options.remove("api");
        let s = d
            .sync_script(&[TableChange::Alter {
                old: legacy,
                new: old,
            }])
            .unwrap();
        assert!(s.statements.is_empty());
        assert!(s.warnings[0].contains("convert"), "{:?}", s.warnings);
    }

    #[test]
    fn the_new_menu_offers_a_document_index_and_a_conversion() {
        let t = crate::drivers()[0].create_templates();
        let doc = t
            .iter()
            .find(|t| t.template.contains("\"schema\""))
            .expect("a document index");
        assert!(!doc.template.contains("\"dimension\": 1536,\n  \"metric\""));
        assert!(
            t.iter().any(|t| t.template.contains("/convert")),
            "a conversion"
        );
    }
}
