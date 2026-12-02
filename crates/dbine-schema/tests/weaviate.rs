//! Conversions into and out of Weaviate: a collection is the table and an
//! object is a row, with `id` (the object's UUID), typed properties and one
//! column per named vector.
//!
//! The first half works offline, with tables spelled the way each driver's
//! `database_schema` reports them, and checks that the target driver's own
//! DDL takes what the conversion gives. The second half (`#[ignore]`)
//! creates a converted pgvector table on a real Weaviate, loads an object
//! the way a migration does, reads the collection back and converts it to
//! PostgreSQL; it drops its collection first and at the end, also when it
//! fails partway:
//!
//! ```sh
//! DBINE_TEST_WEAVIATE_URL=http://127.0.0.1:25067 \
//!   cargo test -p dbine-schema --test weaviate -- --ignored
//! ```

mod common;

use dbine_driver::{
    ColumnDef, ConnectionConfig, ForeignKeyDef, IndexDef, KeyDef, QueryOutcome, Session,
    TableSchema, VectorIndex,
};
use dbine_schema::{convert, Conversion, IssueCode, Options, Severity};
use serde_json::{json, Value};

// ---- offline -----------------------------------------------------------------

fn col(name: &str, ty: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        nullable: true,
        ..Default::default()
    }
}

fn not_null(mut c: ColumnDef) -> ColumnDef {
    c.nullable = false;
    c
}

fn vix(algorithm: Option<&str>, metric: Option<&str>, params: &[(&str, &str)]) -> VectorIndex {
    VectorIndex {
        algorithm: algorithm.map(str::to_string),
        metric: metric.map(str::to_string),
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

fn vector_index(name: &str, column: &str, kind: Option<&str>, v: VectorIndex) -> IndexDef {
    IndexDef {
        name: name.into(),
        columns: vec![column.into()],
        kind: kind.map(str::to_string),
        vector: Some(v),
        ..Default::default()
    }
}

fn index(name: &str, columns: &[&str], unique: bool) -> IndexDef {
    IndexDef {
        name: name.into(),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        unique,
        ..Default::default()
    }
}

fn table(name: &str, columns: Vec<ColumnDef>, pk: &[&str], indexes: Vec<IndexDef>) -> TableSchema {
    TableSchema {
        kind: "table".into(),
        schema: Some("public".into()),
        name: name.into(),
        columns,
        primary_key: (!pk.is_empty()).then(|| KeyDef {
            name: Some(format!("{name}_pkey")),
            columns: pk.iter().map(|c| c.to_string()).collect(),
        }),
        indexes,
        ..Default::default()
    }
}

fn ty<'a>(t: &'a TableSchema, c: &str) -> &'a str {
    &common::col(t, c).data_type
}

fn index_on<'a>(t: &'a TableSchema, c: &str, vector: bool) -> &'a IndexDef {
    t.indexes
        .iter()
        .find(|i| i.columns == [c] && i.vector.is_some() == vector)
        .unwrap_or_else(|| panic!("no index on {c} in {}: {:?}", t.name, t.indexes))
}

fn has(c: &Conversion, code: IssueCode, object: Option<&str>, says: &str) -> bool {
    c.issues.iter().any(|i| {
        i.code == code
            && (object.is_none() || i.object.as_deref() == object)
            && i.message.contains(says)
    })
}

/// The DDL the target driver writes (panics if it refuses a table).
fn ddl(driver: &str, tables: &[TableSchema]) -> String {
    common::target_ddl(driver, tables).join("\n\n")
}

/// The body of a Weaviate script's `POST /v1/schema` (comments skipped).
fn class_body(script: &str) -> Value {
    let (_, body) = script
        .split_once("POST /v1/schema\n")
        .unwrap_or_else(|| panic!("no POST /v1/schema:\n{script}"));
    serde_json::from_str(body.split("\n\n").next().unwrap()).unwrap()
}

fn target_of<'a>(c: &'a Conversion, source: &str) -> &'a str {
    c.columns
        .iter()
        .find(|m| m.column == source)
        .map(|m| m.target_column.as_str())
        .unwrap_or_else(|| panic!("no mapping of {source}: {:?}", c.columns))
}

/// A pgvector table as the PostgreSQL driver reads it.
fn pg_docs() -> TableSchema {
    table(
        "docs",
        vec![
            not_null(col("id", "bigint")),
            col("Title", "character varying(200)"),
            col("body", "text"),
            col("price", "numeric(10,2)"),
            col("stock", "integer"),
            col("ratio", "double precision"),
            col("published", "boolean"),
            col("created", "timestamp with time zone"),
            col("local time", "timestamp without time zone"),
            col("day", "date"),
            col("ref", "uuid"),
            col("tags", "text[]"),
            col("meta", "jsonb"),
            col("photo", "bytea"),
            col("embedding", "vector(768)"),
            col("thumb", "halfvec(4)"),
            col("raw", "vector(3)"),
            col("sp", "sparsevec(30000)"),
        ],
        &["id"],
        vec![
            vector_index(
                "docs_embedding",
                "embedding",
                Some("hnsw"),
                vix(
                    Some("hnsw"),
                    Some("cosine"),
                    &[("m", "24"), ("ef_construction", "80")],
                ),
            ),
            vector_index(
                "docs_thumb",
                "thumb",
                Some("ivfflat"),
                vix(Some("ivfflat"), Some("l2"), &[("lists", "100")]),
            ),
            index("docs_stock", &["stock"], false),
            index("docs_title_lang", &["Title", "body"], true),
        ],
    )
}

#[test]
fn pgvector_table_into_a_weaviate_collection() {
    let c = convert(&[pg_docs()], "postgres", "weaviate", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.name, "Docs");
    assert_eq!(t.kind, "collection");
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("docs"),
        "«Docs»"
    ));
    // The bigint key isn't a UUID: each object gets a new one, and the key
    // stays a property (Weaviate reserves `id`).
    assert_eq!(ty(t, "id"), "uuid");
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "UUID nuevo"));
    assert_eq!(target_of(&c, "id"), "source_id");
    assert_eq!(ty(t, "source_id"), "int");
    // Names, types.
    assert_eq!(target_of(&c, "Title"), "title");
    assert_eq!(target_of(&c, "local time"), "local_time");
    for (column, want) in [
        ("title", "text"),
        ("body", "text"),
        ("price", "number"),
        ("stock", "int"),
        ("ratio", "number"),
        ("published", "boolean"),
        ("created", "date"),
        ("local_time", "date"),
        ("day", "date"),
        ("ref", "uuid"),
        ("tags", "text[]"),
        ("meta", "text"),
        ("photo", "blob"),
        ("embedding", "vector(768)"),
        ("thumb", "vector(4)"),
        ("raw", "vector(3)"),
        ("sp", "text"),
    ] {
        assert_eq!(ty(t, column), want, "{column}");
    }
    assert!(has(&c, IssueCode::TimeZoneLoss, None, "UTC"));
    assert!(has(&c, IssueCode::TypeApproximated, None, "JSON libre"));
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        None,
        "vectores dispersos"
    ));
    // The vector indexes: HNSW with its settings; ivfflat becomes HNSW, l2
    // is l2-squared; a vector without one gets l2-squared too.
    let e = index_on(t, "embedding", true).vector.as_ref().unwrap();
    assert_eq!(
        (e.algorithm.as_deref(), e.metric.as_deref()),
        (Some("hnsw"), Some("cosine"))
    );
    assert_eq!(e.params.get("m").map(String::as_str), Some("24"));
    let th = index_on(t, "thumb", true).vector.as_ref().unwrap();
    assert_eq!(
        (th.algorithm.as_deref(), th.metric.as_deref()),
        (Some("hnsw"), Some("l2"))
    );
    assert!(has(&c, IssueCode::IndexChanged, None, "ivfflat"));
    let raw = index_on(t, "raw", true).vector.as_ref().unwrap();
    assert_eq!(raw.metric.as_deref(), Some("l2"));
    assert!(has(&c, IssueCode::IndexChanged, Some("raw"), "l2-squared"));
    // The other indexes: a number's is a range index; a unique one of two
    // columns is plain, one per property.
    assert_eq!(index_on(t, "stock", false).kind.as_deref(), Some("range"));
    assert!(index_on(t, "title", false).kind.is_none());
    assert!(index_on(t, "body", false).kind.is_none());
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_title_lang"),
        "únicos"
    ));

    // The driver's own DDL takes it.
    let script = ddl("weaviate", &c.tables);
    let body = class_body(&script);
    assert_eq!(body["class"], "Docs");
    let prop = |n: &str| {
        body["properties"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == n)
            .cloned()
            .unwrap_or_else(|| panic!("no property {n}: {body}"))
    };
    assert_eq!(prop("source_id")["dataType"], json!(["int"]));
    assert_eq!(prop("stock")["indexRangeFilters"], json!(true));
    assert_eq!(prop("photo")["dataType"], json!(["blob"]));
    let vc = &body["vectorConfig"];
    assert_eq!(vc["embedding"]["vectorIndexType"], "hnsw");
    assert_eq!(vc["embedding"]["vectorIndexConfig"]["distance"], "cosine");
    assert_eq!(vc["embedding"]["vectorIndexConfig"]["maxConnections"], 24);
    assert_eq!(vc["thumb"]["vectorIndexConfig"]["distance"], "l2-squared");
    assert_eq!(vc["raw"]["vectorIndexConfig"]["distance"], "l2-squared");
    assert!(vc.get("sp").is_none(), "{vc}");
}

#[test]
fn a_uuid_key_is_the_object_id() {
    let t = table(
        "notes",
        vec![
            not_null(col("note_id", "uuid")),
            col("text", "text"),
            col("id", "integer"),
        ],
        &["note_id"],
        vec![],
    );
    let c = convert(&[t], "postgres", "weaviate", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(target_of(&c, "note_id"), "id");
    assert_eq!(target_of(&c, "id"), "source_id");
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("note_id"),
        "id de cada objeto"
    ));
    assert!(!c
        .issues
        .iter()
        .any(|i| i.code == IssueCode::PrimaryKeyDropped));
    assert_eq!(t.columns.iter().filter(|c| c.name == "id").count(), 1);
    ddl("weaviate", &c.tables);
    // No key at all: a new UUID per object, said.
    let bare = table("logs", vec![col("line", "text")], &[], vec![]);
    let c = convert(&[bare], "postgres", "weaviate", &Options::default()).unwrap();
    assert_eq!(ty(&c.tables[0], "id"), "uuid");
    assert!(has(&c, IssueCode::PrimaryKeyAdded, None, "UUID"));
}

#[test]
fn foreign_keys_and_references_are_notes() {
    // Another engine's foreign key: Weaviate has none.
    let customers = table(
        "customers",
        vec![not_null(col("id", "uuid")), col("name", "text")],
        &["id"],
        vec![],
    );
    let mut orders = table(
        "orders",
        vec![not_null(col("id", "uuid")), col("customer_id", "uuid")],
        &["id"],
        vec![],
    );
    orders.foreign_keys.push(ForeignKeyDef {
        name: Some("orders_customer".into()),
        columns: vec!["customer_id".into()],
        ref_schema: None,
        ref_table: "customers".into(),
        ref_columns: vec!["id".into()],
        on_delete: Some("CASCADE".into()),
        on_update: None,
    });
    let c = convert(
        &[customers, orders],
        "postgres",
        "weaviate",
        &Options::default(),
    )
    .unwrap();
    assert!(c.tables[1].foreign_keys.is_empty());
    assert!(has(&c, IssueCode::ForeignKeyDropped, None, "customers"));
    assert_eq!(ty(&c.tables[1], "customer_id"), "uuid");
    ddl("weaviate", &c.tables);
}

/// A collection as the Weaviate driver reads it: a cross-reference to
/// Author (a foreign key to its id), typed properties and named vectors.
fn weaviate_books() -> Vec<TableSchema> {
    let author = TableSchema {
        kind: "collection".into(),
        schema: None,
        name: "Author".into(),
        columns: vec![not_null(col("id", "uuid")), col("name", "text")],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        ..Default::default()
    };
    let book = TableSchema {
        kind: "collection".into(),
        schema: None,
        name: "Book".into(),
        columns: vec![
            not_null(col("id", "uuid")),
            col("title", "text"),
            col("pages", "int"),
            col("price", "number"),
            col("published", "date"),
            col("tags", "text[]"),
            col("cover", "blob"),
            col("where", "geoCoordinates"),
            col("by", "Author"),
            col("text", "vector(4)"),
            col("image", "vector"),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            vector_index(
                "text",
                "text",
                None,
                vix(Some("hnsw"), Some("cosine"), &[("m", "32")]),
            ),
            vector_index("image", "image", None, vix(Some("flat"), Some("l2"), &[])),
        ],
        foreign_keys: vec![ForeignKeyDef {
            name: Some("by→Author".into()),
            columns: vec!["by".into()],
            ref_schema: None,
            ref_table: "Author".into(),
            ref_columns: vec!["id".into()],
            on_delete: None,
            on_update: None,
        }],
        ..Default::default()
    };
    vec![author, book]
}

#[test]
fn a_weaviate_collection_into_postgres() {
    let c = convert(
        &weaviate_books(),
        "weaviate",
        "postgres",
        &Options::default(),
    )
    .unwrap();
    let t = &c.tables[1];
    for (column, want) in [
        ("id", "uuid"),
        ("title", "text"),
        ("pages", "bigint"),
        ("price", "double precision"),
        ("published", "timestamp(6) with time zone"),
        ("tags", "text[]"),
        ("cover", "bytea"),
        ("by", "jsonb"),
        ("text", "vector(4)"),
        ("image", "vector"),
    ] {
        assert!(
            ty(t, column).starts_with(want),
            "{column}: {}",
            ty(t, column)
        );
    }
    // The reference: its beacons, without a foreign key.
    assert!(t.foreign_keys.is_empty(), "{:?}", t.foreign_keys);
    assert!(has(&c, IssueCode::ForeignKeyDropped, None, "beacons"));
    let i = c
        .issues
        .iter()
        .find(|i| i.code == IssueCode::ForeignKeyDropped)
        .unwrap();
    assert_eq!(i.severity, Severity::Info);
    let e = index_on(t, "text", true).vector.as_ref().unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    ddl("postgres", &c.tables);

    // Weaviate to Weaviate: the reference is its property's type, kept.
    let w = convert(
        &weaviate_books(),
        "weaviate",
        "weaviate",
        &Options::default(),
    )
    .unwrap();
    assert_eq!(ty(&w.tables[1], "by"), "Author");
    assert!(
        !w.issues
            .iter()
            .any(|i| i.code == IssueCode::ForeignKeyDropped),
        "{:?}",
        w.issues
    );
    let body = class_body(&ddl("weaviate", &w.tables[1..]));
    assert!(
        body["properties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "by" && p["dataType"] == json!(["Author"])),
        "{body}"
    );
}

// ---- against a real Weaviate -------------------------------------------------

type S = Box<dyn Session>;

const COLLECTION: &str = "Dbine_conv_docs";

async fn weaviate() -> Option<S> {
    let Ok(url) = std::env::var("DBINE_TEST_WEAVIATE_URL") else {
        eprintln!("DBINE_TEST_WEAVIATE_URL no está definida: se saltea");
        return None;
    };
    let cfg = ConnectionConfig {
        driver: "weaviate".into(),
        host: url,
        ..Default::default()
    };
    let d = dbine_drivers::find("weaviate").unwrap();
    Some(d.connect(&cfg, None).await.expect("weaviate"))
}

async fn run(s: &mut S, q: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(q, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    if let Some(e) = &out.error {
        panic!("{q}: {e}");
    }
    out
}

async fn cleanup() {
    if let Some(mut s) = weaviate().await {
        common::exec_quiet(&mut s, &[&format!("DELETE /v1/schema/{COLLECTION}")]).await;
    }
}

async fn scenario() {
    let mut s = weaviate().await.unwrap();
    let mut src = pg_docs();
    src.name = "dbine_conv_docs".into();
    let c = convert(&[src], "postgres", "weaviate", &Options::default()).unwrap();
    assert_eq!(c.tables[0].name, COLLECTION);
    for script in common::target_ddl("weaviate", &c.tables) {
        run(&mut s, &script).await;
    }
    // An object as a migration loads it.
    let embedding: Vec<f32> = (0..768).map(|i| (i % 7) as f32 / 7.0).collect();
    run(
        &mut s,
        &format!(
            "POST /v1/batch/objects\n{}",
            json!({"objects": [{
                "class": COLLECTION,
                "id": "00000000-0000-0000-0000-000000000001",
                "properties": {"source_id": 1, "title": "uno", "stock": 7, "day": "2024-01-31T00:00:00Z",
                               "created": "2024-01-31T13:45:00.123456Z", "price": 12.5, "tags": ["a", "b"]},
                "vectors": {"embedding": embedding, "thumb": [0.5, 0.25, 0.0, 1.0], "raw": [1, 2, 3]}
            }]})
        ),
    )
    .await;
    // The range index takes the stock's range filter.
    let out = run(
        &mut s,
        &format!("{{ Aggregate {{ {COLLECTION}(where: {{path: [\"stock\"], operator: GreaterThan, valueInt: 5}}) {{ meta {{ count }} }} }} }}"),
    )
    .await;
    assert_eq!(out.results[0].rows[0][0], json!(1), "{:?}", out.results);

    // Read back: what the conversion made, as Weaviate reports it.
    let back = common::read(&mut s, &[COLLECTION]).await;
    let t = back.first().expect("the collection is read back");
    assert_eq!(common::col(t, "embedding").data_type, "vector(768)");
    assert_eq!(common::col(t, "thumb").data_type, "vector(4)");
    assert_eq!(common::col(t, "stock").data_type, "int");
    let e = index_on(t, "embedding", true).vector.as_ref().unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    assert_eq!(e.params.get("m").map(String::as_str), Some("24"));
    assert_eq!(
        index_on(t, "raw", true)
            .vector
            .as_ref()
            .unwrap()
            .metric
            .as_deref(),
        Some("l2")
    );

    // And on to PostgreSQL.
    let pg = convert(&back, "weaviate", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "embedding"), "vector(768)");
    assert_eq!(ty(p, "id"), "uuid");
    assert!(ty(p, "source_id").starts_with("bigint"));
    assert!(ty(p, "created").starts_with("timestamp"));
    ddl("postgres", &pg.tables);
}

#[tokio::test]
#[ignore]
async fn live_pgvector_into_weaviate_and_back() {
    if std::env::var("DBINE_TEST_WEAVIATE_URL").is_err() {
        eprintln!("DBINE_TEST_WEAVIATE_URL not set; skipping");
        return;
    }
    cleanup().await;
    let outcome = tokio::spawn(scenario()).await;
    cleanup().await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
