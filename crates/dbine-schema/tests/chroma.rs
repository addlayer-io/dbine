//! Conversions into and out of Chroma: a collection is the table and a
//! record is a row, with `id` (text), `document` and `uri` (text), the
//! metadata keys (flat values: text, integers, floats, booleans) and one
//! `embedding` per record.
//!
//! The first half works offline, with tables spelled the way each driver's
//! `database_schema` reports them, and checks that the target driver's own
//! DDL takes what the conversion gives. The second half (`#[ignore]`)
//! creates a converted pgvector table on a real Chroma, loads a record the
//! way a migration does, reads the collection back and converts it to
//! PostgreSQL; it drops its collection first and at the end, also when it
//! fails partway:
//!
//! ```sh
//! DBINE_TEST_CHROMA_URL=http://127.0.0.1:25064 \
//!   cargo test -p dbine-schema --test chroma -- --ignored
//! ```

mod common;

use dbine_driver::{
    ColumnDef, ConnectionConfig, IndexDef, KeyDef, QueryOutcome, Session, TableSchema, VectorIndex,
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

fn index(name: &str, columns: &[&str], kind: Option<&str>, unique: bool) -> IndexDef {
    IndexDef {
        name: name.into(),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        kind: kind.map(str::to_string),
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

fn column<'a>(t: &'a TableSchema, c: &str) -> &'a ColumnDef {
    t.columns
        .iter()
        .find(|x| x.name == c)
        .unwrap_or_else(|| panic!("no column {c} in {}: {:?}", t.name, t.columns))
}

fn ty<'a>(t: &'a TableSchema, c: &str) -> &'a str {
    &column(t, c).data_type
}

fn has(c: &Conversion, code: IssueCode, object: Option<&str>, says: &str) -> bool {
    c.issues.iter().any(|i| {
        i.code == code
            && (object.is_none() || i.object.as_deref() == object)
            && i.message.contains(says)
    })
}

fn severity_of(c: &Conversion, code: IssueCode, object: &str) -> Option<Severity> {
    c.issues
        .iter()
        .find(|i| i.code == code && i.object.as_deref() == Some(object))
        .map(|i| i.severity)
}

/// The DDL the target driver writes (panics if it refuses a table).
fn ddl(driver: &str, tables: &[TableSchema]) -> String {
    common::target_ddl(driver, tables).join("\n\n")
}

/// The body of a Chroma script's `POST /collections`.
fn create_body(script: &str) -> Value {
    let head = "POST /collections\n";
    let at = script
        .find(head)
        .unwrap_or_else(|| panic!("no create:\n{script}"));
    serde_json::from_str(&script[at + head.len()..]).unwrap()
}

/// The target column a source column's data goes to.
fn target_of<'a>(c: &'a Conversion, source: &str) -> &'a str {
    c.columns
        .iter()
        .find(|m| m.column == source)
        .map(|m| m.target_column.as_str())
        .unwrap_or_else(|| panic!("no mapping of {source}: {:?}", c.columns))
}

/// A pgvector table as the PostgreSQL driver reads it: a dense vector with
/// HNSW, a half-precision one with IVFFlat, a sparse one, and the usual
/// columns of a document table.
fn pg_docs() -> TableSchema {
    table(
        "docs",
        vec![
            not_null(col("id", "bigint")),
            col("title", "character varying(200)"),
            col("document", "text"),
            col("price", "numeric(10,2)"),
            col("stock", "integer"),
            col("ratio", "double precision"),
            col("published", "boolean"),
            col("created", "timestamp with time zone"),
            col("day", "date"),
            col("ref", "uuid"),
            col("tags", "text[]"),
            col("meta", "jsonb"),
            col("emb", "vector(768)"),
            col("thumb", "halfvec(4)"),
            col("sp", "sparsevec(30000)"),
        ],
        &["id"],
        vec![
            vector_index(
                "docs_emb_idx",
                "emb",
                Some("hnsw"),
                vix(
                    Some("hnsw"),
                    Some("cosine"),
                    &[("m", "16"), ("ef_construction", "64")],
                ),
            ),
            vector_index(
                "docs_thumb_idx",
                "thumb",
                Some("ivfflat"),
                vix(Some("ivfflat"), Some("l2"), &[("lists", "100")]),
            ),
            vector_index(
                "docs_sp_idx",
                "sp",
                Some("hnsw"),
                vix(Some("hnsw"), Some("ip"), &[]),
            ),
            index("docs_title_key", &["title"], None, true),
            index("docs_meta_idx", &["meta"], Some("gin"), false),
        ],
    )
}

/// pgvector → Chroma: the key is the record's id, as text; `document` is
/// the record's document; one embedding (the indexed vector, renamed),
/// with its index's space and parameters; the other dense vector stays in
/// the metadata as a list of numbers, said; the sparse vector is Chroma Cloud's, said;
/// metadata is flat: lists and JSON as their text, dates as text; the
/// other indexes aren't needed. The Chroma driver's script takes it.
#[test]
fn pgvector_table_into_a_chroma_collection() {
    let c = convert(&[pg_docs()], "postgres", "chroma", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!((t.kind.as_str(), t.name.as_str()), ("collection", "docs"));
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(target_of(&c, "id"), "id");
    assert_eq!(target_of(&c, "emb"), "embedding");
    for (name, expected) in [
        ("id", "string"),
        ("title", "string"),
        ("document", "string"),
        ("price", "float"),
        ("stock", "integer"),
        ("ratio", "float"),
        ("published", "boolean"),
        ("created", "string"),
        ("day", "string"),
        ("ref", "string"),
        ("tags", "string"),
        ("meta", "string"),
        ("embedding", "vector(768)"),
        ("thumb", "array"),
        ("sp", "sparse_vector"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    // The id is text; the key's numbers go as text.
    assert!(has(&c, IssueCode::TypeChanged, Some("id"), "texto"));
    // What is said about flat metadata.
    assert!(has(&c, IssueCode::TypeApproximated, Some("meta"), "JSON"));
    assert!(has(&c, IssueCode::TypeApproximated, Some("tags"), "lista"));
    assert!(has(&c, IssueCode::TypeApproximated, Some("day"), "texto"));
    assert!(has(&c, IssueCode::TypeChanged, Some("price"), "15 dígitos"));
    // One embedding per record: the indexed one, renamed; the other is
    // text, with what it loses.
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("emb"),
        "embedding"
    ));
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("thumb"),
        "un solo embedding"
    ));
    assert_eq!(
        severity_of(&c, IssueCode::TypeApproximated, "thumb"),
        Some(Severity::Warning)
    );
    // The sparse vector is Chroma Cloud's.
    assert!(has(&c, IssueCode::TypeChanged, Some("sp"), "Chroma Cloud"));

    // The indexes: the embedding's, with its space and parameters; the
    // rest left out, each with why.
    assert_eq!(t.indexes.len(), 1, "{:?}", t.indexes);
    let e = &t.indexes[0];
    assert_eq!(e.columns, ["embedding"]);
    let v = e.vector.as_ref().unwrap();
    assert_eq!(
        (v.algorithm.as_deref(), v.metric.as_deref()),
        (Some("hnsw"), Some("cosine"))
    );
    assert_eq!(v.params.get("m").map(String::as_str), Some("16"));
    assert_eq!(
        v.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_thumb_idx"),
        "embedding"
    ));
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_sp_idx"),
        "disperso"
    ));
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_title_key"),
        "únicos"
    ));
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_meta_idx"),
        "invertido"
    ));

    // The Chroma driver's script: no sparse vector index (only Chroma
    // Cloud had one, and it is shutting down), said; the configuration form
    // with the embedding's index.
    let script = ddl("chroma", &c.tables);
    let body = create_body(&script);
    assert_eq!(body["name"], "docs");
    assert!(body.get("schema").is_none(), "{script}");
    assert!(!script.contains("sparse_vector"), "{script}");
    assert!(script.contains("«sp» es un vector disperso"), "{script}");
    assert_eq!(
        body["configuration"]["hnsw"],
        json!({"space": "cosine", "ef_construction": 64, "max_neighbors": 16}),
        "{script}"
    );
    // Without it, the same request, and nothing to say about it.
    let mut plain = c.tables.clone();
    plain[0].columns.retain(|c| c.name != "sp");
    let script = ddl("chroma", &plain);
    assert_eq!(create_body(&script), body);
    assert!(!script.contains("vector disperso"), "{script}");
}

/// A vector without an index gets l2, which keeps the values as they come;
/// a table without a vector can't be loaded, said; columns named like the
/// record's own fields, but not them, move to the metadata.
#[test]
fn the_embedding_its_space_and_the_records_own_names() {
    let t = table(
        "items",
        vec![
            not_null(col("code", "integer")),
            col("v", "vector(3)"),
            col("score", "double precision"),
            col("uri", "integer"),
            col("embedding", "text"),
        ],
        &["code"],
        vec![],
    );
    let c = convert(&[t], "postgres", "chroma", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(target_of(&c, "code"), "id");
    assert_eq!(target_of(&c, "v"), "embedding");
    assert_eq!(target_of(&c, "embedding"), "metadata.embedding");
    assert_eq!(target_of(&c, "score"), "metadata.score");
    assert_eq!(target_of(&c, "uri"), "metadata.uri");
    let v = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(
        (v.algorithm.as_deref(), v.metric.as_deref()),
        (Some("hnsw"), Some("l2"))
    );
    assert!(has(&c, IssueCode::IndexChanged, Some("embedding"), "l2"));
    ddl("chroma", &c.tables);

    // No vector at all.
    let plain = table(
        "plain",
        vec![not_null(col("id", "integer"))],
        &["id"],
        vec![],
    );
    let c = convert(&[plain], "postgres", "chroma", &Options::default()).unwrap();
    assert!(c
        .issues
        .iter()
        .any(|i| i.severity == Severity::Warning && i.message.contains("embedding")));
}

/// The id: a key of one column is the id (renamed, as text); a key of
/// several, or none, leaves each record a new UUID, said; a column `id`
/// that isn't the key moves to the metadata.
#[test]
fn record_ids_from_the_key() {
    let two = table(
        "pairs",
        vec![
            not_null(col("a", "integer")),
            not_null(col("b", "text")),
            col("id", "text"),
            col("v", "vector(2)"),
        ],
        &["a", "b"],
        vec![],
    );
    let c = convert(&[two], "postgres", "chroma", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.columns[0].name, "id");
    assert_eq!(t.columns[0].data_type, "string");
    assert_eq!(target_of(&c, "id"), "metadata.id");
    assert_eq!(target_of(&c, "a"), "a");
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "UUID"));
    let none = table("nokey", vec![col("v", "vector(2)")], &[], vec![]);
    let c = convert(&[none], "postgres", "chroma", &Options::default()).unwrap();
    assert_eq!(c.tables[0].columns[0].name, "id");
    assert!(has(&c, IssueCode::PrimaryKeyAdded, None, "UUID"));
}

/// Distances and algorithms from other engines in Chroma's terms.
#[test]
fn vector_indexes_from_other_engines() {
    let with = |v: VectorIndex, ty: &str| {
        let t = table(
            "t",
            vec![not_null(col("id", "integer")), col("v", ty)],
            &["id"],
            vec![vector_index("t_v_idx", "v", None, v)],
        );
        convert(&[t], "postgres", "chroma", &Options::default()).unwrap()
    };
    // IVFFlat becomes HNSW, without its parameters.
    let c = with(
        vix(Some("ivfflat"), Some("ip"), &[("lists", "100")]),
        "vector(4)",
    );
    let v = c.tables[0].indexes[0].vector.clone().unwrap();
    assert_eq!(
        (v.algorithm.as_deref(), v.metric.as_deref()),
        (Some("hnsw"), Some("ip"))
    );
    assert!(v.params.is_empty());
    assert!(has(&c, IssueCode::IndexChanged, Some("t_v_idx"), "ivfflat"));
    // L1 isn't Chroma's: the index is left out, and the embedding gets l2.
    let c = with(vix(Some("hnsw"), Some("l1"), &[]), "vector(4)");
    assert!(has(&c, IssueCode::IndexDropped, Some("t_v_idx"), "l1"));
    let v = c.tables[0].indexes[0].vector.clone().unwrap();
    assert_eq!(v.metric.as_deref(), Some("l2"));
    // Bits by Hamming: 0 and 1 by l2, the same ranking.
    let c = with(vix(Some("hnsw"), Some("hamming"), &[]), "bit(8)");
    let v = c.tables[0].indexes[0].vector.clone().unwrap();
    assert_eq!(v.metric.as_deref(), Some("l2"));
    assert!(has(&c, IssueCode::IndexChanged, Some("t_v_idx"), "hamming"));
    // A quantization isn't Chroma's to set.
    let c = with(
        vix(
            Some("hnsw"),
            Some("cosine"),
            &[("quantization", "int8"), ("m", "8")],
        ),
        "vector(4)",
    );
    let v = c.tables[0].indexes[0].vector.clone().unwrap();
    assert!(!v.params.contains_key("quantization"));
    assert_eq!(v.params.get("m").map(String::as_str), Some("8"));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("t_v_idx"),
        "cuantiza"
    ));
    // An index that doesn't say its algorithm is HNSW.
    let c = with(vix(None, Some("cosine"), &[]), "vector(4)");
    let v = c.tables[0].indexes[0].vector.clone().unwrap();
    assert_eq!(v.algorithm.as_deref(), Some("hnsw"));
    ddl("chroma", &c.tables);
}

/// A collection as the Chroma driver's `database_schema` reads it.
fn chroma_docs() -> TableSchema {
    TableSchema {
        kind: "collection".into(),
        name: "docs".into(),
        columns: vec![
            not_null(col("id", "string")),
            col("document", "string"),
            col("uri", "string"),
            col("genre", "string"),
            not_null(col("n", "integer")),
            col("price", "float"),
            col("ok", "boolean"),
            col("tags", "array"),
            col("metadata.id", "string"),
            not_null(col("embedding", "vector(3)")),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![vector_index(
            "embedding",
            "embedding",
            None,
            vix(
                Some("hnsw"),
                Some("cosine"),
                &[
                    ("m", "32"),
                    ("ef_construction", "200"),
                    ("ef_search", "100"),
                    ("resize_factor", "1.2"),
                    ("sync_threshold", "1000"),
                ],
            ),
        )],
        options: [("metadata".to_string(), r#"{"owner":"it"}"#.to_string())]
            .into_iter()
            .collect(),
        ..Default::default()
    }
}

/// Chroma → PostgreSQL: the types its records hold, the embedding and its
/// index; PostgreSQL's DDL takes it.
#[test]
fn chroma_collection_into_postgres() {
    let c = convert(&[chroma_docs()], "chroma", "postgres", &Options::default()).unwrap();
    let t = &c.tables[0];
    for (name, expected) in [
        ("id", "text"),
        ("document", "text"),
        ("genre", "text"),
        ("n", "bigint"),
        ("price", "double precision"),
        ("ok", "boolean"),
        ("tags", "jsonb"),
        ("embedding", "vector(3)"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    let v = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(v.metric.as_deref(), Some("cosine"));
    ddl("postgres", &c.tables);
}

/// Chroma into Chroma keeps everything, settings and options included.
#[test]
fn chroma_into_chroma() {
    let c = convert(&[chroma_docs()], "chroma", "chroma", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "embedding"), "vector(3)");
    assert_eq!(ty(t, "tags"), "array");
    assert_eq!(target_of(&c, "metadata.id"), "metadata.id");
    let v = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(v.params.get("ef_search").map(String::as_str), Some("100"));
    assert_eq!(
        t.options.get("metadata").map(String::as_str),
        Some(r#"{"owner":"it"}"#)
    );
    let body = create_body(&ddl("chroma", &c.tables));
    assert_eq!(body["metadata"], json!({"owner": "it"}));
    assert_eq!(body["configuration"]["hnsw"]["max_neighbors"], 32);
}

/// Names Chroma takes: a collection's (3 to 512 of `[a-zA-Z0-9._-]`), and
/// metadata keys that don't start with `#` or `$`.
#[test]
fn names_chroma_takes() {
    let t = table(
        "a b",
        vec![
            not_null(col("id", "integer")),
            col("#tag", "text"),
            col("v", "vector(2)"),
        ],
        &["id"],
        vec![],
    );
    let c = convert(&[t], "postgres", "chroma", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.name, "a_b");
    assert_eq!(target_of(&c, "#tag"), "_tag");
    ddl("chroma", &c.tables);
}

// ---- against a real Chroma -------------------------------------------------

type S = Box<dyn Session>;

const COLLECTION: &str = "dbine_conv_docs";

async fn chroma() -> Option<S> {
    let Ok(url) = std::env::var("DBINE_TEST_CHROMA_URL") else {
        eprintln!("DBINE_TEST_CHROMA_URL no está definida: se saltea");
        return None;
    };
    let cfg = ConnectionConfig {
        driver: "chroma".into(),
        host: url,
        ..Default::default()
    };
    let d = dbine_drivers::find("chroma").unwrap();
    Some(d.connect(&cfg, None).await.expect("chroma"))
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

/// Drops the collection, its record first: Chroma 1.4's own server leaves a dropped
/// collection's list metadata behind, and new records of any collection pick it up.
async fn cleanup() {
    if let Some(mut s) = chroma().await {
        common::exec_quiet(
            &mut s,
            &[
                &format!("POST /collections/{COLLECTION}/delete\n{{\"ids\": [\"1\"]}}"),
                &format!("DELETE /collections/{COLLECTION}"),
            ],
        )
        .await;
    }
}

async fn scenario() {
    let mut s = chroma().await.unwrap();
    // Chroma's own server has no sparse vectors: the table without it.
    let mut src = pg_docs();
    src.name = COLLECTION.into();
    src.columns.retain(|c| c.name != "sp");
    src.indexes.retain(|i| i.name != "docs_sp_idx");
    let c = convert(&[src], "postgres", "chroma", &Options::default()).unwrap();
    for script in common::target_ddl("chroma", &c.tables) {
        run(&mut s, &script).await;
    }
    // A record as a migration loads it: the key as text, the metadata as
    // flat values (a JSON object and PostgreSQL's arrays as their text), the
    // other vector as a list of numbers.
    let embedding: Vec<f32> = (0..768).map(|i| (i % 7) as f32 / 7.0).collect();
    run(
        &mut s,
        &format!(
            "POST /collections/{COLLECTION}/add\n{}",
            json!({
                "ids": ["1"],
                "embeddings": [embedding],
                "documents": ["el documento"],
                "metadatas": [{"title": "uno", "price": 12.5, "day": "2024-01-31",
                               "meta": "{\"a\":1}", "tags": "{x,y}", "thumb": [0.5, 0.25, 0.0, 1.0]}]
            })
        ),
    )
    .await;
    // The metadata's inverted indexes take those values: a where finds it.
    let out = run(
        &mut s,
        &format!(
            "POST /collections/{COLLECTION}/get\n{}",
            json!({"where": {"$and": [{"title": "uno"}, {"price": {"$gt": 10}}]}, "include": ["metadatas"]})
        ),
    )
    .await;
    assert_eq!(out.results[0].rows.len(), 1, "{:?}", out.results);

    // Read back: what the conversion made, as Chroma reports it.
    let back = common::read(&mut s, &[COLLECTION]).await;
    let t = back.first().expect("the collection is read back");
    assert_eq!(common::col(t, "embedding").data_type, "vector(768)");
    assert_eq!(common::col(t, "title").data_type, "string");
    assert_eq!(common::col(t, "price").data_type, "float");
    let e = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    assert_eq!(
        e.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    assert_eq!(e.params.get("m").map(String::as_str), Some("16"));

    // And on to PostgreSQL: the embedding and the metadata's types.
    let pg = convert(&back, "chroma", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "embedding"), "vector(768)");
    assert_eq!(ty(p, "price"), "double precision");
    assert_eq!(ty(p, "title"), "text");
    assert_eq!(ty(p, "id"), "text");
    ddl("postgres", &pg.tables);
}

#[tokio::test]
#[ignore]
async fn live_pgvector_into_chroma_and_back() {
    if std::env::var("DBINE_TEST_CHROMA_URL").is_err() {
        eprintln!("DBINE_TEST_CHROMA_URL not set; skipping");
        return;
    }
    cleanup().await;
    let outcome = tokio::spawn(scenario()).await;
    cleanup().await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
