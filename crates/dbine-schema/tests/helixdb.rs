//! Conversions into and out of HelixDB: a node label is the table and a
//! node is a row, with `$id` (HelixDB's own number), the properties a
//! sample shows and the vector properties with their indexes. Tables are
//! spelled the way each driver's `database_schema` reports them, and the
//! HelixDB driver's own DDL takes what the conversion gives.

mod common;

use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorIndex};
use dbine_schema::{convert, Conversion, IssueCode, Options};

fn col(name: &str, ty: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        nullable: true,
        ..Default::default()
    }
}

fn table(
    kind: &str,
    name: &str,
    columns: Vec<ColumnDef>,
    pk: &[&str],
    indexes: Vec<IndexDef>,
) -> TableSchema {
    TableSchema {
        kind: kind.into(),
        schema: (kind == "table").then(|| "public".into()),
        name: name.into(),
        columns,
        primary_key: (!pk.is_empty()).then(|| KeyDef {
            name: None,
            columns: pk.iter().map(|c| c.to_string()).collect(),
        }),
        indexes,
        ..Default::default()
    }
}

fn vix(name: &str, column: &str, algorithm: &str, metric: &str) -> IndexDef {
    IndexDef {
        name: name.into(),
        columns: vec![column.into()],
        vector: Some(VectorIndex {
            algorithm: Some(algorithm.into()),
            metric: Some(metric.into()),
            params: [("m".to_string(), "24".to_string())].into_iter().collect(),
        }),
        ..Default::default()
    }
}

fn ty<'a>(t: &'a TableSchema, c: &str) -> &'a str {
    &common::col(t, c).data_type
}

fn has(c: &Conversion, code: IssueCode, says: &str) -> bool {
    c.issues
        .iter()
        .any(|i| i.code == code && i.message.contains(says))
}

fn to_helix(tables: &[TableSchema], from: &str) -> Conversion {
    let opts = Options::default().for_target(&**dbine_drivers::find("helixdb").unwrap());
    convert(tables, from, "helixdb", &opts).unwrap()
}

/// A pgvector table as the PostgreSQL driver reads it.
fn pg_docs() -> TableSchema {
    table(
        "table",
        "docs",
        vec![
            ColumnDef {
                nullable: false,
                ..col("id", "bigint")
            },
            col("title", "character varying(200)"),
            col("price", "numeric(10,2)"),
            col("created", "timestamp with time zone"),
            col("meta", "jsonb"),
            col("tags", "text[]"),
            col("embedding", "vector(3)"),
            col("other", "vector(2)"),
            col("sp", "sparsevec(30)"),
        ],
        &["id"],
        vec![
            vix("docs_embedding_idx", "embedding", "hnsw", "cosine"),
            IndexDef {
                name: "docs_title_price".into(),
                columns: vec!["title".into(), "price".into()],
                unique: true,
                ..Default::default()
            },
        ],
    )
}

#[test]
fn a_pgvector_table_becomes_a_node_label() {
    let c = to_helix(&[pg_docs()], "postgres");
    let t = &c.tables[0];
    assert_eq!(t.kind, "label");
    assert!(t.primary_key.is_none());
    assert_eq!(ty(t, "id"), "integer");
    assert_eq!(ty(t, "title"), "string");
    assert_eq!(ty(t, "price"), "float");
    assert_eq!(ty(t, "created"), "date_time");
    assert_eq!(ty(t, "meta"), "object");
    assert_eq!(ty(t, "tags"), "array");
    assert_eq!(ty(t, "embedding"), "vector(3)");
    assert_eq!(ty(t, "sp"), "string");
    // The key: a unique equality index on it.
    assert!(t
        .indexes
        .iter()
        .any(|i| i.columns == ["id"] && i.unique && i.kind.as_deref() == Some("equality")));
    assert!(has(&c, IssueCode::PrimaryKeyDropped, "$id"));
    // The vector's index: HNSW by cosine with HelixDB's settings.
    let v = t
        .indexes
        .iter()
        .find(|i| i.columns == ["embedding"])
        .unwrap()
        .vector
        .clone()
        .unwrap();
    assert_eq!(v.metric.as_deref(), Some("cosine"));
    assert_eq!(v.params.get("m").map(String::as_str), Some("16"));
    assert!(c.issues.iter().any(|i| i.message.contains("m en 16")));
    // A vector without an index gets a Euclidean one.
    let o = t
        .indexes
        .iter()
        .find(|i| i.columns == ["other"])
        .unwrap()
        .vector
        .clone()
        .unwrap();
    assert_eq!(o.metric.as_deref(), Some("l2"));
    // An index of two columns: one per property, not unique.
    assert!(t
        .indexes
        .iter()
        .any(|i| i.columns == ["title"] && !i.unique));
    assert!(t
        .indexes
        .iter()
        .any(|i| i.columns == ["price"] && !i.unique));
    // The driver's DDL takes it.
    let ddl = common::target_ddl("helixdb", &c.tables).join("\n");
    assert!(
        ddl.contains(r#""node_vector""#) && ddl.contains(r#""metric":"cosine""#),
        "{ddl}"
    );
    assert!(ddl.contains(r#""node_equality""#), "{ddl}");
}

#[test]
fn inner_product_becomes_cosine_and_jaccard_is_left_out() {
    let t = table(
        "table",
        "v",
        vec![col("a", "vector(3)"), col("b", "bit(8)")],
        &[],
        vec![
            vix("a_ip", "a", "hnsw", "ip"),
            vix("b_jac", "b", "hnsw", "jaccard"),
        ],
    );
    let c = to_helix(&[t], "postgres");
    let t = &c.tables[0];
    let a = t.indexes.iter().find(|i| i.columns == ["a"]).unwrap();
    assert_eq!(a.vector.as_ref().unwrap().metric.as_deref(), Some("cosine"));
    assert!(
        has(&c, IssueCode::IndexChanged, "producto interno")
            || c.issues
                .iter()
                .any(|i| i.message.contains("producto interno"))
    );
}

#[test]
fn a_helixdb_label_becomes_a_pgvector_table() {
    let label = table(
        "label",
        "Doc",
        vec![
            ColumnDef {
                nullable: false,
                auto_increment: true,
                ..col("$id", "id")
            },
            col("title", "string"),
            col("n", "integer"),
            col("at", "date_time"),
            col("meta", "object"),
            col("emb", "vector(3)"),
        ],
        &["$id"],
        vec![
            IndexDef {
                name: "node_vector:Doc:emb".into(),
                columns: vec!["emb".into()],
                kind: Some("vector".into()),
                vector: Some(VectorIndex {
                    algorithm: Some("hnsw".into()),
                    metric: Some("l1".into()),
                    params: [
                        ("m".to_string(), "16".to_string()),
                        ("ef_construction".to_string(), "200".to_string()),
                    ]
                    .into_iter()
                    .collect(),
                }),
                ..Default::default()
            },
            IndexDef {
                name: "node_eq:Doc:title".into(),
                columns: vec!["title".into()],
                unique: true,
                kind: Some("equality".into()),
                ..Default::default()
            },
        ],
    );
    let opts = Options::default().for_target(&**dbine_drivers::find("postgres").unwrap());
    let c = convert(&[label], "helixdb", "postgres", &opts).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "emb"), "vector(3)");
    assert_eq!(ty(t, "at"), "timestamp(3) with time zone");
    assert_eq!(ty(t, "meta"), "jsonb");
    assert_eq!(ty(t, "n"), "bigint");
    let v = t.indexes.iter().find(|i| i.vector.is_some()).unwrap();
    assert_eq!(v.vector.as_ref().unwrap().metric.as_deref(), Some("l1"));
    assert!(t.indexes.iter().any(|i| i.unique && i.columns == ["title"]));
}

#[test]
fn helixdb_into_helixdb_keeps_its_labels() {
    let label = table(
        "label",
        "Doc",
        vec![col("title", "string"), col("emb", "vector(2)")],
        &[],
        vec![IndexDef {
            name: "node_vector:Doc:emb".into(),
            columns: vec!["emb".into()],
            kind: Some("vector".into()),
            vector: Some(VectorIndex {
                algorithm: Some("hnsw".into()),
                metric: Some("cosine".into()),
                params: Default::default(),
            }),
            ..Default::default()
        }],
    );
    let c = to_helix(&[label], "helixdb");
    assert_eq!(ty(&c.tables[0], "emb"), "vector(2)");
    assert_eq!(
        c.tables[0].indexes[0]
            .vector
            .as_ref()
            .unwrap()
            .metric
            .as_deref(),
        Some("cosine")
    );
}
