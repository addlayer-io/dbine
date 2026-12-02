//! A label's shape: its counts, a sample of its rows, and its indexes
//! (found by asking the server, see `catalog`), as columns, definitions and
//! table schemas.
//!
//! HelixDB stores a labeled property graph without a schema: a label
//! exists while an element has it, and its properties are whatever its
//! elements hold. The columns are those of a sample (`SAMPLE` rows), with
//! the type seen first and `nullable` when an element lacks it.

use crate::api::{self, Api};
use crate::catalog::{self, Index, IndexKind, Metric};
use crate::native::{self, obj, s, Entity};
use crate::rows;
use dbine_driver::{ColumnDef, ColumnInfo, ForeignKeyDef, KeyDef, Result, TableSchema};
use dbine_driver_elasticsearch::json::J;
use futures::StreamExt;

/// Rows a label's sample reads to know its properties.
pub const SAMPLE: u64 = 100;

/// Probes sent at once while looking for a label's indexes.
const PROBES_AT_ONCE: usize = 8;

/// Every label of nodes and of edges with how many elements have it: one
/// read that groups each by `$label`.
pub async fn label_counts(api: &Api) -> Result<Vec<(Entity, String, u64)>> {
    labels_of(api, &[Entity::Node, Entity::Edge]).await
}

/// [`label_counts`] of only these entities (a folder of the tree).
pub async fn labels_of(api: &Api, entities: &[Entity]) -> Result<Vec<(Entity, String, u64)>> {
    if entities.is_empty() {
        return Ok(Vec::new());
    }
    let request = native::request(
        false,
        "dbine_labels",
        entities
            .iter()
            .map(|e| (e.plural(), group_by_label(*e)))
            .collect(),
    );
    let answer = api.query(&request).await?;
    Ok(counts_of(&answer))
}

/// Every element of `entity`, counted by `$label`.
pub fn group_by_label(entity: Entity) -> J {
    native::obj([(
        "group_count",
        native::obj([
            (
                "input",
                native::obj([(entity.plural(), native::obj([("reference", s("all"))]))]),
            ),
            ("property", s("$label")),
        ]),
    )])
}

/// The labels in `label_counts`' answer, by name.
pub fn counts_of(answer: &J) -> Vec<(Entity, String, u64)> {
    let mut out = Vec::new();
    for (key, entity) in [("nodes", Entity::Node), ("edges", Entity::Edge)] {
        for g in answer.get(key).and_then(J::as_arr).unwrap_or_default() {
            if let Some(label) = g.get("$label").and_then(J::as_str) {
                out.push((
                    entity,
                    label.to_string(),
                    g.get("count").and_then(J::as_u64).unwrap_or(0),
                ));
            }
        }
    }
    out.sort_by(|a, b| (a.0, a.1.to_lowercase(), &a.1).cmp(&(b.0, b.1.to_lowercase(), &b.1)));
    out
}

/// How many elements have `label`.
pub async fn count(api: &Api, entity: Entity, label: &str) -> Result<u64> {
    let request = native::request(
        false,
        "dbine_count",
        vec![(
            "count",
            native::obj([(
                "count",
                native::obj([("input", native::of_label(entity, label))]),
            )]),
        )],
    );
    Ok(api
        .query(&request)
        .await?
        .get("count")
        .and_then(J::as_u64)
        .unwrap_or(0))
}

/// The first `n` elements of a label, with every property.
pub async fn sample(api: &Api, entity: Entity, label: &str, n: u64) -> Result<Vec<J>> {
    let request = native::request(
        false,
        "dbine_sample",
        vec![(
            "rows",
            native::all_properties(entity, native::limit(native::of_label(entity, label), n)),
        )],
    );
    Ok(api
        .query(&request)
        .await?
        .get("rows")
        .and_then(J::as_arr)
        .map(<[J]>::to_vec)
        .unwrap_or_default())
}

/// A property seen in a sample: its name, the type of its first value,
/// whether every element has it, and what its values are.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub name: String,
    pub data_type: &'static str,
    pub everywhere: bool,
    /// Non-empty arrays of numbers (a vector index could hold it).
    pub numbers: bool,
    /// Strings or lists of strings (a text index could hold it).
    pub texts: bool,
    /// Scalars or typed arrays (an equality or range index could hold it).
    pub scalar: bool,
}

/// The properties of a sample, in order of appearance (system names left
/// out).
pub fn seen(sample: &[J]) -> Vec<Seen> {
    let mut out: Vec<Seen> = Vec::new();
    for row in sample {
        for (k, v) in row.as_obj().map(Vec::as_slice).unwrap_or_default() {
            if k.starts_with('$') {
                continue;
            }
            let i = match out.iter().position(|p| &p.name == k) {
                Some(i) => i,
                None => {
                    out.push(Seen {
                        name: k.clone(),
                        data_type: "",
                        everywhere: true,
                        numbers: false,
                        texts: false,
                        scalar: false,
                    });
                    out.len() - 1
                }
            };
            let p = &mut out[i];
            if p.data_type.is_empty() {
                p.data_type = type_of(v);
            }
            match v {
                J::Arr(items)
                    if !items.is_empty() && items.iter().all(|x| matches!(x, J::Num(_))) =>
                {
                    p.numbers = true;
                    p.scalar = true;
                }
                J::Arr(items)
                    if !items.is_empty() && items.iter().all(|x| matches!(x, J::Str(_))) =>
                {
                    p.texts = true;
                    p.scalar = true;
                }
                J::Str(_) => {
                    p.texts = true;
                    p.scalar = true;
                }
                J::Bool(_) | J::Num(_) => p.scalar = true,
                _ => {}
            }
        }
    }
    for p in &mut out {
        p.everywhere = sample
            .iter()
            .all(|r| r.get(&p.name).is_some_and(|v| !matches!(v, J::Null)));
        // Every value a HelixDB date-time: a date-time property.
        let dates = sample
            .iter()
            .filter_map(|r| r.get(&p.name))
            .filter(|v| !matches!(v, J::Null))
            .all(|v| matches!(v, J::Str(t) if crate::transfer::is_helix_date(t)));
        if dates && p.data_type == "string" {
            p.data_type = "date_time";
        }
    }
    out
}

fn type_of(v: &J) -> &'static str {
    match v {
        J::Null => "",
        J::Bool(_) => "boolean",
        J::Num(n) if n.is_f64() => "float",
        J::Num(_) => "integer",
        J::Str(_) => "string",
        J::Arr(_) => "array",
        J::Obj(_) => "object",
    }
}

/// A probe's answer: the body, or the server's error code and message.
enum Answer {
    Ok,
    Failed { code: String, msg: String },
}

async fn probe(api: &Api, path: &str, body: &J) -> Result<Answer> {
    let (status, text) = api.send("POST", path, Some(&body.compact())).await?;
    if status < 400 {
        return Ok(Answer::Ok);
    }
    let parsed = J::parse(&text).ok();
    Ok(Answer::Failed {
        code: api::error_code(&text).unwrap_or_default(),
        msg: parsed
            .as_ref()
            .and_then(|j| j.get("msg"))
            .map(J::text)
            .unwrap_or(text),
    })
}

/// A search of one hit, as a read request: `vector` or `text`.
fn search(entity: Entity, label: &str, property: &str, query: (&str, J), tenant: Option<&J>) -> J {
    let op = format!("{}_search_{}", query.0, entity.plural());
    let input_key = if query.0 == "vector" {
        "query_vector"
    } else {
        "query_text"
    };
    let mut fields = vec![
        ("label".to_string(), s(label)),
        ("property".to_string(), s(property)),
        (input_key.to_string(), query.1),
        ("k".to_string(), native::literal(1)),
    ];
    if let Some(t) = tenant {
        fields.push(("tenant_value".to_string(), t.clone()));
    }
    native::request(
        false,
        "dbine_index_probe",
        vec![("hits", J::Obj(vec![(op, J::Obj(fields))]))],
    )
}

fn floats(values: Vec<f64>) -> J {
    obj([(
        "value",
        obj([(
            "f32_array",
            J::Arr(
                values
                    .into_iter()
                    .filter_map(serde_json::Number::from_f64)
                    .map(J::Num)
                    .collect(),
            ),
        )]),
    )])
}

/// A tenant value for probing a tenant-partitioned index: any value finds
/// the index; the hits don't matter.
fn probe_tenant() -> J {
    obj([("value", obj([("string", s("dbine_probe"))]))])
}

/// The vector index of a property, if it has one: its dimension from the
/// error a one-number query gets, its distance from how a zero vector
/// (cosine refuses it) and a huge one (Euclidean refuses it) are taken.
pub async fn probe_vector(
    api: &Api,
    entity: Entity,
    label: &str,
    property: &str,
) -> Result<Option<IndexKind>> {
    let mut tenant: Option<String> = None;
    let mut dims = None;
    for _ in 0..2 {
        let t = tenant.as_ref().map(|_| probe_tenant());
        let req = search(
            entity,
            label,
            property,
            ("vector", floats(vec![1.0])),
            t.as_ref(),
        );
        match probe(api, "/v2/query", &req).await? {
            Answer::Ok => dims = Some(1),
            Answer::Failed { code, msg } => {
                if code == "index_not_found" {
                    return Ok(None);
                }
                if code == "invalid_vector_dimension" {
                    dims = catalog::expected_dimension(&msg);
                } else if let Some(t) = catalog::tenant_property(&msg).filter(|_| tenant.is_none())
                {
                    tenant = Some(t);
                    continue;
                } else {
                    return Ok(None);
                }
            }
        }
        break;
    }
    let Some(dims) = dims else {
        return Ok(None);
    };
    let t = tenant.as_ref().map(|_| probe_tenant());
    let zero = search(
        entity,
        label,
        property,
        ("vector", floats(vec![0.0; dims as usize])),
        t.as_ref(),
    );
    let metric = match probe(api, "/v2/query", &zero).await? {
        Answer::Failed { code, .. } if code == "zero_norm_cosine_vector" => Some(Metric::Cosine),
        Answer::Ok => {
            let huge = search(
                entity,
                label,
                property,
                ("vector", floats(vec![1e20; dims as usize])),
                t.as_ref(),
            );
            match probe(api, "/v2/query", &huge).await? {
                Answer::Failed { code, msg }
                    if code == "vector_component_magnitude_exceeded"
                        && msg.contains("Euclidean") =>
                {
                    Some(Metric::Euclidean)
                }
                Answer::Ok => Some(Metric::Manhattan),
                Answer::Failed { .. } => None,
            }
        }
        Answer::Failed { .. } => None,
    };
    Ok(Some(IndexKind::Vector {
        dims,
        metric,
        tenant,
    }))
}

/// The text index of a property, if it has one.
pub async fn probe_text(
    api: &Api,
    entity: Entity,
    label: &str,
    property: &str,
) -> Result<Option<IndexKind>> {
    let text = obj([("value", obj([("string", s("dbine"))]))]);
    let req = search(entity, label, property, ("text", text.clone()), None);
    match probe(api, "/v2/query", &req).await? {
        Answer::Ok => Ok(Some(IndexKind::Text { tenant: None })),
        Answer::Failed { msg, .. } => match catalog::tenant_property(&msg) {
            Some(t) => Ok(Some(IndexKind::Text { tenant: Some(t) })),
            None => Ok(None),
        },
    }
}

/// A Cypher name in backquotes.
pub fn cypher_name(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// The equality and range indexes of a node property, from the plans of
/// `= 0` and `> 0` on it (HelixDB's plans name the index they read).
pub async fn probe_secondary(api: &Api, label: &str, property: &str) -> Result<Vec<IndexKind>> {
    let mut out = Vec::new();
    for op in ["=", ">"] {
        let statement = format!(
            "MATCH (n:{}) WHERE n.{} {op} 0 RETURN n",
            cypher_name(label),
            cypher_name(property)
        );
        let body = J::Obj(vec![("query".into(), J::Str(statement))]);
        let (status, text) = api
            .send("POST", "/v2/cypher/explain", Some(&body.compact()))
            .await?;
        if status >= 400 {
            continue;
        }
        let Ok(plan) = J::parse(&text) else { continue };
        if let Some(kind) = catalog::planned_index(&plan, label, property) {
            if !out.contains(&kind) {
                out.push(kind);
            }
        }
    }
    Ok(out)
}

/// The indexes of a label, found from its sample's properties: vector
/// indexes on numeric arrays, text indexes on texts, and (nodes only, with
/// Cypher) equality and range indexes on scalars.
pub async fn indexes(
    api: &Api,
    entity: Entity,
    label: &str,
    sample: &[J],
    cypher: bool,
) -> Result<Vec<Index>> {
    let props = seen(sample);
    #[derive(Clone, Copy)]
    enum Probe {
        Vector,
        Text,
        Secondary,
    }
    let mut tasks = Vec::new();
    for p in &props {
        if p.numbers {
            tasks.push((p.name.clone(), Probe::Vector));
        }
        if p.texts {
            tasks.push((p.name.clone(), Probe::Text));
        }
        if p.scalar && cypher && entity == Entity::Node {
            tasks.push((p.name.clone(), Probe::Secondary));
        }
    }
    let results: Vec<(usize, Result<Vec<IndexKind>>, String)> = futures::stream::iter(
        tasks
            .into_iter()
            .enumerate()
            .map(|(i, (name, kind))| async move {
                let r = match kind {
                    Probe::Vector => probe_vector(api, entity, label, &name)
                        .await
                        .map(|k| k.into_iter().collect()),
                    Probe::Text => probe_text(api, entity, label, &name)
                        .await
                        .map(|k| k.into_iter().collect()),
                    Probe::Secondary => probe_secondary(api, label, &name).await,
                };
                (i, r, name)
            }),
    )
    .buffer_unordered(PROBES_AT_ONCE)
    .collect()
    .await;
    let mut results = results;
    results.sort_by_key(|(i, _, _)| *i);
    let mut out = Vec::new();
    for (_, r, name) in results {
        for kind in r? {
            out.push(Index {
                entity,
                label: label.to_string(),
                property: name.clone(),
                kind,
            });
        }
    }
    Ok(out)
}

/// The id columns of an element: `$id`, and an edge's `$from` and `$to`.
fn id_columns(entity: Entity) -> Vec<(&'static str, bool)> {
    match entity {
        Entity::Node => vec![("$id", true)],
        Entity::Edge => vec![("$id", true), ("$from", false), ("$to", false)],
    }
}

/// A label's columns: ids, the sample's properties, then its vectors.
pub fn columns(entity: Entity, sample: &[J], indexes: &[Index]) -> Vec<ColumnInfo> {
    table_columns(entity, sample, indexes)
        .into_iter()
        .map(|c| ColumnInfo {
            primary_key: c.name == "$id",
            name: c.name,
            data_type: c.data_type,
            nullable: c.nullable,
            auto_increment: c.auto_increment,
            default_value: None,
        })
        .collect()
}

fn table_columns(entity: Entity, sample: &[J], indexes: &[Index]) -> Vec<ColumnDef> {
    let specs = catalog::vector_specs(indexes);
    let mut out: Vec<ColumnDef> = id_columns(entity)
        .into_iter()
        .map(|(name, generated)| ColumnDef {
            name: name.into(),
            data_type: "id".into(),
            nullable: false,
            auto_increment: generated,
            ..ColumnDef::default()
        })
        .collect();
    let props = seen(sample);
    let mut vectors = Vec::new();
    for p in &props {
        match specs.iter().find(|s| s.property == p.name) {
            Some(spec) => vectors.push(ColumnDef {
                name: p.name.clone(),
                data_type: rows::vector_column(&p.name, spec.dims).type_name,
                nullable: !p.everywhere,
                ..ColumnDef::default()
            }),
            None => out.push(ColumnDef {
                name: p.name.clone(),
                data_type: p.data_type.to_string(),
                nullable: !p.everywhere,
                ..ColumnDef::default()
            }),
        }
    }
    // A vector index on a property no sampled element has.
    for spec in &specs {
        if !props.iter().any(|p| p.name == spec.property) {
            vectors.push(ColumnDef {
                name: spec.property.clone(),
                data_type: rows::vector_column(&spec.property, spec.dims).type_name,
                nullable: true,
                ..ColumnDef::default()
            });
        }
    }
    out.extend(vectors);
    out
}

/// The labels an edge label joins: its sources' and targets' labels, from
/// one read grouping its edges by each end's label.
pub async fn edge_ends(api: &Api, label: &str) -> Result<(Vec<String>, Vec<String>)> {
    let group = |end: &str| {
        native::obj([(
            "group_count",
            native::obj([
                ("input", native::of_label(Entity::Edge, label)),
                ("property", s(&format!("{end}.$label"))),
            ]),
        )])
    };
    let request = native::request(
        false,
        "dbine_edge_ends",
        vec![("from", group("$from")), ("to", group("$to"))],
    );
    let answer = api.query(&request).await?;
    let labels = |key: &str, end: &str| -> Vec<String> {
        answer
            .get(key)
            .and_then(J::as_arr)
            .unwrap_or_default()
            .iter()
            .filter_map(|g| g.get(&format!("{end}.$label")).map(J::text))
            .collect()
    };
    Ok((labels("from", "$from"), labels("to", "$to")))
}

/// A label as a table: ids, properties and vectors as columns, `$id` as its
/// key, its indexes, and for an edge label that always joins the same two
/// labels, `$from` and `$to` as foreign keys to their `$id`.
pub fn table_schema(
    entity: Entity,
    label: &str,
    sample: &[J],
    indexes: &[Index],
    ends: Option<&(Vec<String>, Vec<String>)>,
) -> TableSchema {
    let mut foreign_keys = Vec::new();
    if let Some((from, to)) = ends {
        for (column, labels) in [("$from", from), ("$to", to)] {
            if let [one] = labels.as_slice() {
                foreign_keys.push(ForeignKeyDef {
                    name: Some(format!("{label}{column}")),
                    columns: vec![column.into()],
                    ref_schema: None,
                    ref_table: one.clone(),
                    ref_columns: vec!["$id".into()],
                    on_delete: Some("CASCADE".into()),
                    on_update: None,
                });
            }
        }
    }
    TableSchema {
        kind: entity.kind().into(),
        schema: None,
        name: label.to_string(),
        columns: table_columns(entity, sample, indexes),
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["$id".into()],
        }),
        foreign_keys,
        indexes: indexes.iter().map(Index::index_def).collect(),
        ..TableSchema::default()
    }
}

/// A label's definition: what it is, how many elements have it, the
/// properties of its sample, and the request that creates its indexes.
pub fn definition(
    entity: Entity,
    label: &str,
    count: u64,
    sample: &[J],
    indexes: &[Index],
) -> String {
    use crate::ddl::shown;
    // The names as `shown` (their line breaks and other control characters
    // escaped): each of these comments is one line, whatever the names
    // hold, and keeps its translated text.
    let label = shown(label);
    let mut text = match entity {
        Entity::Node => {
            format!("// Etiqueta de nodos {label}. Nodos con esta etiqueta: {count}.\n")
        }
        Entity::Edge => {
            format!("// Etiqueta de aristas {label}. Aristas con esta etiqueta: {count}.\n")
        }
    };
    let cols = table_columns(entity, sample, indexes);
    let props: Vec<String> = cols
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
    if props.is_empty() {
        text.push_str("// HelixDB no declara propiedades, y la muestra no tiene ninguna.\n");
    } else {
        text.push_str(&format!(
            "// HelixDB no declara propiedades. Las de una muestra de {SAMPLE} elementos: {}.\n",
            props.join(", ")
        ));
    }
    if indexes.is_empty() {
        text.push_str("// Sin índices.\n");
        return text;
    }
    text.push_str("// Sus índices:\n");
    text.push_str(&crate::ddl::create_request(indexes, true));
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::IndexKind;

    fn sample() -> Vec<J> {
        vec![
            J::parse(r#"{"$id":0,"$label":"Doc","embedding":[0.1,0.2,0.3],"n":1,"title":"one","tags":["a"]}"#).unwrap(),
            J::parse(r#"{"$id":1,"$label":"Doc","title":"two","meta":{"k":1},"n":null}"#).unwrap(),
        ]
    }

    fn vector_index() -> Index {
        Index {
            entity: Entity::Node,
            label: "Doc".into(),
            property: "embedding".into(),
            kind: IndexKind::Vector {
                dims: 3,
                metric: Some(Metric::Cosine),
                tenant: None,
            },
        }
    }

    #[test]
    fn counts_by_label() {
        let answer = J::parse(r#"{"edges":[{"$label":"CITES","count":3}],"nodes":[{"$label":"doc","count":2},{"$label":"Author","count":5}]}"#).unwrap();
        assert_eq!(
            counts_of(&answer),
            vec![
                (Entity::Node, "Author".into(), 5),
                (Entity::Node, "doc".into(), 2),
                (Entity::Edge, "CITES".into(), 3)
            ]
        );
    }

    #[test]
    fn properties_seen() {
        let s = seen(&sample());
        let names: Vec<&str> = s.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["embedding", "n", "title", "tags", "meta"]);
        assert!(s[0].numbers && !s[0].everywhere);
        assert_eq!(s[1].data_type, "integer");
        assert!(!s[1].everywhere, "a null counts as missing");
        assert!(s[2].texts && s[2].everywhere && s[2].scalar);
        assert!(s[3].texts);
        assert!(!s[4].scalar && !s[4].texts);
    }

    #[test]
    fn date_times_are_seen_as_such() {
        let rows = vec![
            J::parse(r#"{"$id":0,"at":"2024-01-31T10:00:00.000Z","t":"2024-01-31T10:00:00.000Z"}"#)
                .unwrap(),
            J::parse(r#"{"$id":1,"at":null,"t":"hola"}"#).unwrap(),
        ];
        let s = seen(&rows);
        assert_eq!(s[0].data_type, "date_time");
        assert_eq!(s[1].data_type, "string");
    }

    #[test]
    fn columns_put_vectors_last() {
        let cols = columns(Entity::Node, &sample(), &[vector_index()]);
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["$id", "n", "title", "tags", "meta", "embedding"]);
        assert!(cols[0].primary_key && cols[0].auto_increment && !cols[0].nullable);
        assert_eq!(cols[5].data_type, "vector(3)");
        let edge = columns(Entity::Edge, &[], &[]);
        let names: Vec<&str> = edge.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["$id", "$from", "$to"]);
    }

    #[test]
    fn an_edge_table_with_its_ends() {
        let ends = (
            vec!["Doc".to_string()],
            vec!["Doc".to_string(), "Author".to_string()],
        );
        let t = table_schema(Entity::Edge, "CITES", &[], &[], Some(&ends));
        assert_eq!(t.kind, crate::EDGE);
        assert_eq!(t.foreign_keys.len(), 1);
        assert_eq!(t.foreign_keys[0].columns, ["$from"]);
        assert_eq!(t.foreign_keys[0].ref_table, "Doc");
        assert_eq!(t.primary_key.unwrap().columns, ["$id"]);
    }

    #[test]
    fn definitions_list_properties_and_indexes() {
        let d = definition(Entity::Node, "Doc", 2, &sample(), &[vector_index()]);
        assert!(
            d.starts_with("// Etiqueta de nodos Doc. Nodos con esta etiqueta: 2.\n"),
            "{d}"
        );
        assert!(d.contains("embedding (vector(3))"), "{d}");
        assert!(d.contains("POST /v2/query"), "{d}");
        assert!(d.contains("\"node_vector\""), "{d}");
        let d = definition(Entity::Edge, "CITES", 0, &[], &[]);
        assert!(d.contains("Sin índices"), "{d}");
    }

    /// A label or property name with a line break (HelixDB keeps any
    /// name) stays on its comment's line: the definition runs only the
    /// request that creates its indexes, or nothing.
    #[test]
    fn names_with_line_breaks_stay_in_their_comments() {
        let sample = vec![J::parse(
            r#"{"$id":0,"$label":"Doc","x\nMATCH (n) RETURN n\n//":1,"y\rMATCH (m) RETURN m":2}"#,
        )
        .unwrap()];
        for label in [
            "Doc",
            "Doc\nMATCH (n) RETURN n\n//",
            "Doc\rMATCH (n) RETURN n",
            "Doc\u{2028}MATCH (n) RETURN n",
        ] {
            for (indexes, units) in [(vec![], 0), (vec![vector_index()], 1)] {
                let d = definition(Entity::Node, label, 1, &sample, &indexes);
                assert_eq!(crate::console::split(&d).len(), units, "{d}");
                assert!(
                    !d.contains(['\r', '\u{2028}', '\u{2029}', '\u{85}']),
                    "{d:?}"
                );
                assert!(
                    !d.lines().any(|l| l.trim_start().starts_with("MATCH")),
                    "{d:?}"
                );
            }
        }
    }

    #[test]
    fn probes_are_reads() {
        let r = search(
            Entity::Edge,
            "CITES",
            "e",
            ("vector", floats(vec![1.0])),
            None,
        );
        assert_eq!(r.get("request_type").and_then(J::as_str), Some("read"));
        assert!(r.compact().contains(r#""vector_search_edges":{"label":"CITES","property":"e","query_vector":{"value":{"f32_array":[1.0]}},"k":{"literal":1}}"#), "{}", r.compact());
        assert_eq!(cypher_name("a`b"), "`a``b`");
    }
}
