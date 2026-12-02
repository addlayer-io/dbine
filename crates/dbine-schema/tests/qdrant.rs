//! Conversions into and out of Qdrant: a collection is the table and a point
//! is a row, with `id` (the point id, an unsigned integer or a UUID), the
//! payload's fields (typed only by their indexes) and one column per vector.
//!
//! The first half works offline, with tables spelled the way each driver's
//! `database_schema` reports them, and checks that the target driver's own
//! DDL takes what the conversion gives. The second half (`#[ignore]`)
//! creates a converted pgvector table on a real Qdrant, loads a point the
//! way a migration does, reads the collection back and converts it to
//! PostgreSQL; it drops its collection first and at the end, also when it
//! fails partway:
//!
//! ```sh
//! DBINE_TEST_QDRANT_URL=http://127.0.0.1:25061 \
//!   cargo test -p dbine-schema --test qdrant -- --ignored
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

fn with_options(mut c: ColumnDef, opts: &[(&str, &str)]) -> ColumnDef {
    for (k, v) in opts {
        c.options.insert(k.to_string(), v.to_string());
    }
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

/// A vector index as the source driver lists it.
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

fn find_index<'a>(t: &'a TableSchema, name: &str) -> Option<&'a IndexDef> {
    t.indexes.iter().find(|i| i.name == name)
}

/// The index on column `c` alone (a vector index when `vector`).
fn index_on<'a>(t: &'a TableSchema, c: &str, vector: bool) -> &'a IndexDef {
    t.indexes
        .iter()
        .find(|i| i.columns == [c] && i.vector.is_some() == vector)
        .unwrap_or_else(|| panic!("no index on {c} in {}: {:?}", t.name, t.indexes))
}

/// An issue with `code` about `object` whose message says `says`.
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

/// The body of a Qdrant script's `PUT /collections/<name>`.
fn create_body(script: &str, name: &str) -> Value {
    let head = format!("PUT /collections/{name}\n");
    let block = script
        .split("\n\n")
        .find(|b| b.contains(&head))
        .unwrap_or_else(|| panic!("no create of {name}:\n{script}"));
    serde_json::from_str(block.split_once(&head).unwrap().1).unwrap()
}

/// A Qdrant script's payload index requests: (field, field_schema).
fn payload_indexes(script: &str, name: &str) -> Vec<(String, Value)> {
    let head = format!("PUT /collections/{name}/index?wait=true\n");
    script
        .split("\n\n")
        .filter_map(|b| b.split_once(&head))
        .map(|(_, body)| {
            let v: Value = serde_json::from_str(body).unwrap();
            (
                v["field_name"].as_str().unwrap().to_string(),
                v["field_schema"].clone(),
            )
        })
        .collect()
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
/// payload of a document table.
fn pg_docs() -> TableSchema {
    table(
        "docs",
        vec![
            not_null(col("id", "bigint")),
            col("title", "character varying(200)"),
            col("body", "text"),
            col("lang", "character(2)"),
            col("price", "numeric(10,2)"),
            col("stock", "integer"),
            col("ratio", "double precision"),
            col("published", "boolean"),
            col("created", "timestamp with time zone"),
            col("day", "date"),
            col("ref", "uuid"),
            col("tags", "text[]"),
            col("meta", "jsonb"),
            col("embedding", "vector(768)"),
            col("thumb", "halfvec(4)"),
            col("sp", "sparsevec(30000)"),
        ],
        &["id"],
        vec![
            vector_index(
                "docs_embedding_idx",
                "embedding",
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
            index("docs_lang_day_idx", &["lang", "day"], Some("btree"), false),
            index("docs_meta_idx", &["meta"], Some("gin"), false),
        ],
    )
}

/// pgvector → Qdrant: the key is the point id, each vector keeps its size,
/// element and index (HNSW with its `m` and `ef_construction`; IVFFlat
/// becomes HNSW, said), the sparse vector is a sparse vector (searched by
/// its own inverted index, by inner product), and the other indexes are
/// payload indexes of one field each, typed by their column. The Qdrant
/// driver's script takes it.
#[test]
fn pgvector_table_into_a_qdrant_collection() {
    let c = convert(&[pg_docs()], "postgres", "qdrant", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!((t.kind.as_str(), t.name.as_str()), ("collection", "docs"));
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(target_of(&c, "id"), "id");
    for (name, expected) in [
        ("id", "integer"),
        ("title", "keyword"),
        ("body", "keyword"),
        ("lang", "keyword"),
        ("price", "float"),
        ("stock", "integer"),
        ("ratio", "float"),
        ("published", "bool"),
        ("created", "datetime"),
        ("day", "datetime"),
        ("ref", "uuid"),
        ("tags", "keyword"),
        ("meta", "object"),
        ("embedding", "vector(768)"),
        ("thumb", "vector(4, float16)"),
        ("sp", "sparse_vector"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    // Decimals as floats, said; dates as the day's start.
    assert!(has(&c, IssueCode::TypeChanged, Some("price"), "15 dígitos"));
    assert!(has(&c, IssueCode::TypeChanged, Some("day"), "00:00"));

    // The dense vectors' indexes.
    let e = index_on(t, "embedding", true).vector.as_ref().unwrap();
    assert_eq!(
        (e.algorithm.as_deref(), e.metric.as_deref()),
        (Some("hnsw"), Some("cosine"))
    );
    assert_eq!(e.params.get("m").map(String::as_str), Some("16"));
    assert_eq!(
        e.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    // Qdrant keeps a Cosine vector normalized: said, a vector that wasn't
    // of length 1 comes back with other values.
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_embedding_idx"),
        "normalizado"
    ));
    assert!(!has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_thumb_idx"),
        "normalizado"
    ));
    let th = index_on(t, "thumb", true).vector.as_ref().unwrap();
    assert_eq!(
        (th.algorithm.as_deref(), th.metric.as_deref()),
        (Some("hnsw"), Some("l2"))
    );
    assert!(!th.params.contains_key("lists"), "{th:?}");
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_thumb_idx"),
        "ivfflat"
    ));
    // The sparse vector's index is Qdrant's own: no vector index, said.
    assert!(
        t.indexes.iter().all(|i| i.columns != ["sp"]),
        "{:?}",
        t.indexes
    );
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_sp_idx"),
        "disperso"
    ));
    assert_eq!(
        severity_of(&c, IssueCode::IndexDropped, "docs_sp_idx"),
        Some(Severity::Info)
    );

    // Payload indexes: one field each, typed; unique made plain, said; a
    // two-column index one per field; JSON can't be indexed whole.
    let title = index_on(t, "title", false);
    assert!(!title.unique);
    assert_eq!(title.kind.as_deref(), Some("keyword"));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_title_key"),
        "únicos"
    ));
    assert_eq!(index_on(t, "lang", false).kind.as_deref(), Some("keyword"));
    assert_eq!(index_on(t, "day", false).kind.as_deref(), Some("datetime"));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_lang_day_idx"),
        "lang, day"
    ));
    assert!(find_index(t, "docs_meta_idx").is_none());
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_meta_idx"),
        "meta"
    ));
    // What has no type in Qdrant: the payload fields without an index.
    assert!(c.issues.iter().any(|i| i.code == IssueCode::TypeChanged
        && i.object.is_none()
        && i.message.contains("body, price")
        && !i.message.contains("title")));

    // The Qdrant driver's script.
    let script = ddl("qdrant", &c.tables);
    let body = create_body(&script, "docs");
    assert_eq!(
        body["vectors"]["embedding"],
        json!({"size": 768, "distance": "Cosine", "hnsw_config": {"ef_construct": 64}}),
        "{script}"
    );
    assert_eq!(
        body["vectors"]["thumb"],
        json!({"size": 4, "distance": "Euclid", "datatype": "float16"}),
        "{script}"
    );
    assert_eq!(body["sparse_vectors"], json!({"sp": {}}), "{script}");
    assert_eq!(
        payload_indexes(&script, "docs"),
        [
            ("title".to_string(), json!("keyword")),
            ("lang".to_string(), json!("keyword")),
            ("day".to_string(), json!("datetime")),
        ],
        "{script}"
    );
}

/// A collection as the Qdrant driver's `database_schema` reads it.
fn qdrant_docs() -> TableSchema {
    let opts = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let payload = |field: &str, kind: &str, options: &[(&str, &str)]| IndexDef {
        name: field.into(),
        columns: vec![field.into()],
        kind: Some(kind.into()),
        options: opts(options),
        ..Default::default()
    };
    let mut text_ix = vector_index(
        "text",
        "text",
        None,
        vix(
            Some("hnsw"),
            Some("cosine"),
            &[("m", "32"), ("ef_construction", "100")],
        ),
    );
    text_ix.options = opts(&[("hnsw_config", r#"{"payload_m":8}"#)]);
    let mut image_ix = vector_index(
        "image",
        "image",
        None,
        vix(
            Some("hnsw"),
            Some("ip"),
            &[
                ("m", "16"),
                ("ef_construction", "100"),
                ("quantization", "binary"),
            ],
        ),
    );
    image_ix.options = opts(&[("quantization_config", r#"{"binary":{}}"#)]);
    TableSchema {
        kind: "collection".into(),
        name: "docs".into(),
        columns: vec![
            not_null(col("id", "integer")),
            col("title", "keyword"),
            col("body", "text"),
            col("created", "datetime"),
            col("payload.text", "keyword"),
            col("n", "integer"),
            col("price", "float"),
            col("tags", "array"),
            col("meta", "object"),
            col("text", "vector(4)"),
            col("image", "vector(3, uint8)"),
            col("half", "vector(3, float16)"),
            col("colbert", "multivector(2)"),
            with_options(
                col("bm25", "sparse_vector"),
                &[("modifier", "idf"), ("on_disk", "true")],
            ),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            text_ix,
            image_ix,
            vector_index("half", "half", None, vix(Some("hnsw"), Some("l1"), &[])),
            vector_index(
                "colbert",
                "colbert",
                None,
                vix(Some("flat"), Some("l2"), &[]),
            ),
            payload(
                "body",
                "text",
                &[("tokenizer", "word"), ("lowercase", "true")],
            ),
            payload("created", "datetime", &[]),
            payload("payload.text", "keyword", &[]),
            payload("title", "keyword", &[]),
        ],
        options: opts(&[
            ("shard_number", "2"),
            ("on_disk_payload", "true"),
            ("optimizers_config", r#"{"indexing_threshold":10000}"#),
        ]),
        ..Default::default()
    }
}

/// Qdrant → PostgreSQL: the payload's types (indexed or seen), each dense
/// vector with its element and HNSW index; a multivector, which is no
/// vector elsewhere, goes as JSON and its index is left out, said. The
/// PostgreSQL driver's DDL takes it. Qdrant → Qdrant keeps it all.
#[test]
fn qdrant_collection_into_postgres() {
    let c = convert(&[qdrant_docs()], "qdrant", "postgres", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "bigint"),
        ("title", "text"),
        ("body", "text"),
        ("created", "timestamp(6) with time zone"),
        ("payload.text", "text"),
        ("n", "bigint"),
        ("price", "double precision"),
        ("tags", "jsonb"),
        ("meta", "jsonb"),
        ("text", "vector(4)"),
        ("image", "vector(3)"),
        ("half", "halfvec(3)"),
        ("colbert", "jsonb"),
        ("bm25", "sparsevec"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    let text = index_on(t, "text", true).vector.as_ref().unwrap();
    assert_eq!(text.metric.as_deref(), Some("cosine"));
    assert_eq!(text.params.get("m").map(String::as_str), Some("32"));
    assert_eq!(
        index_on(t, "half", true)
            .vector
            .as_ref()
            .unwrap()
            .metric
            .as_deref(),
        Some("l1")
    );
    assert!(find_index(t, "colbert").is_none());
    assert!(has(&c, IssueCode::IndexDropped, Some("colbert"), "vector"));
    // The payload indexes are ordinary ones; Qdrant's own settings are said.
    assert!(index_on(t, "title", false).vector.is_none());
    assert!(has(&c, IssueCode::OptionDropped, Some("body"), "tokenizer"));
    assert!(has(&c, IssueCode::OptionDropped, Some("shard_number"), ""));
    let script = ddl("postgres", &c.tables);
    assert!(script.contains("USING hnsw"), "{script}");
    assert!(script.contains("vector_cosine_ops"), "{script}");

    // Within Qdrant nothing changes.
    let same = convert(&[qdrant_docs()], "qdrant", "qdrant", &Options::default()).unwrap();
    let back = &same.tables[0];
    let src = qdrant_docs();
    assert_eq!(back.columns, src.columns);
    assert_eq!(back.indexes, src.indexes);
    assert_eq!(back.primary_key, src.primary_key);
    assert_eq!(back.options, src.options);
    let body = create_body(&ddl("qdrant", &same.tables), "docs");
    assert_eq!(
        body["vectors"]["colbert"],
        json!({"size": 2, "distance": "Euclid", "multivector_config": {"comparator": "max_sim"}, "hnsw_config": {"m": 0}})
    );
    assert_eq!(
        body["sparse_vectors"]["bm25"],
        json!({"index": {"on_disk": true}, "modifier": "idf"})
    );
}

/// Sparse vectors: pgvector's `sparsevec` is Qdrant's `sparse_vector`,
/// searched by its inverted index by inner product. An index by inner
/// product needs nothing; one by another distance is said to search
/// differently. Back, a sparse vector is pgvector's `sparsevec` and its
/// Qdrant settings are said.
#[test]
fn sparse_vectors_both_ways() {
    let pg = table(
        "terms",
        vec![not_null(col("id", "integer")), col("sp", "sparsevec(5)")],
        &["id"],
        vec![vector_index(
            "terms_sp",
            "sp",
            Some("hnsw"),
            vix(Some("hnsw"), Some("l2"), &[]),
        )],
    );
    let c = convert(&[pg], "postgres", "qdrant", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "sp"), "sparse_vector");
    assert!(t.indexes.is_empty(), "{:?}", t.indexes);
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("terms_sp"),
        "producto interno"
    ));
    assert_eq!(
        severity_of(&c, IssueCode::IndexDropped, "terms_sp"),
        Some(Severity::Warning)
    );
    // Its dimension isn't Qdrant's: said.
    assert!(has(&c, IssueCode::TypeChanged, Some("sp"), "dimensión"));
    let script = ddl("qdrant", &c.tables);
    assert_eq!(
        create_body(&script, "terms"),
        json!({"sparse_vectors": {"sp": {}}}),
        "{script}"
    );

    let q = TableSchema {
        kind: "collection".into(),
        name: "terms".into(),
        columns: vec![
            not_null(col("id", "uuid")),
            with_options(col("bm25", "sparse_vector"), &[("modifier", "idf")]),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        ..Default::default()
    };
    let back = convert(&[q], "qdrant", "postgres", &Options::default()).unwrap();
    let b = &back.tables[0];
    assert_eq!(ty(b, "id"), "uuid");
    assert_eq!(ty(b, "bm25"), "sparsevec");
    assert!(has(
        &back,
        IssueCode::OptionDropped,
        Some("bm25"),
        "modifier"
    ));
    ddl("postgres", &back.tables);
}

/// A multivector (several vectors per point, compared by `max_sim`) has no
/// counterpart in other engines: it goes as JSON, a list of lists, and its
/// index is left out with the reason. Within Qdrant it stays a multivector
/// with its index.
#[test]
fn multivectors() {
    let q = TableSchema {
        kind: "collection".into(),
        name: "pages".into(),
        columns: vec![
            not_null(col("id", "integer")),
            col("colbert", "multivector(128)"),
            col("colpali", "multivector(4, uint8)"),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            vector_index(
                "colbert",
                "colbert",
                None,
                vix(Some("flat"), Some("cosine"), &[]),
            ),
            vector_index(
                "colpali",
                "colpali",
                None,
                vix(
                    Some("hnsw"),
                    Some("ip"),
                    &[("m", "16"), ("ef_construction", "100")],
                ),
            ),
        ],
        ..Default::default()
    };
    for to in ["postgres", "mongodb", "elasticsearch"] {
        let c = convert(std::slice::from_ref(&q), "qdrant", to, &Options::default()).unwrap();
        let t = &c.tables[0];
        assert!(
            t.indexes.iter().all(|i| i.vector.is_none()),
            "{to}: {:?}",
            t.indexes
        );
        for ix in ["colbert", "colpali"] {
            assert!(
                has(&c, IssueCode::IndexDropped, Some(ix), "vector"),
                "{to}: {:?}",
                c.issues
            );
        }
        ddl(to, &c.tables);
    }
    let pg = convert(
        std::slice::from_ref(&q),
        "qdrant",
        "postgres",
        &Options::default(),
    )
    .unwrap();
    assert_eq!(ty(&pg.tables[0], "colbert"), "jsonb");

    let same = convert(
        std::slice::from_ref(&q),
        "qdrant",
        "qdrant",
        &Options::default(),
    )
    .unwrap();
    assert_eq!(same.tables[0].columns, q.columns);
    assert_eq!(same.tables[0].indexes, q.indexes);
    let body = create_body(&ddl("qdrant", &same.tables), "pages");
    assert_eq!(
        body["vectors"]["colpali"],
        json!({"size": 4, "distance": "Dot", "datatype": "uint8", "multivector_config": {"comparator": "max_sim"}})
    );
}

/// The point id: a key of one integer or UUID column is the id (renamed to
/// `id` when it's called otherwise, a non-key `id` moving to the payload as
/// `payload.id`); any other key stays in the payload with an index per
/// field, and the points get new UUIDs, said.
#[test]
fn point_ids_from_the_key() {
    // A UUID key with another name, and an `id` that isn't the key.
    let t = table(
        "notes",
        vec![
            not_null(col("note_id", "uuid")),
            col("id", "integer"),
            col("emb", "vector(3)"),
        ],
        &["note_id"],
        vec![index("notes_id_idx", &["id"], None, false)],
    );
    let c = convert(&[t], "postgres", "qdrant", &Options::default()).unwrap();
    let n = &c.tables[0];
    assert_eq!(n.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(ty(n, "id"), "uuid");
    assert_eq!(target_of(&c, "note_id"), "id");
    assert_eq!(target_of(&c, "id"), "payload.id");
    assert_eq!(ty(n, "payload.id"), "integer");
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("note_id"),
        "«id»"
    ));
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("id"),
        "payload.id"
    ));
    assert_eq!(
        index_on(n, "payload.id", false).kind.as_deref(),
        Some("integer")
    );
    // A vector without an index: Qdrant needs a distance; Euclid, which
    // keeps the values as they are (Cosine would store them normalized),
    // said.
    let emb = index_on(n, "emb", true).vector.as_ref().unwrap();
    assert_eq!(emb.metric.as_deref(), Some("l2"));
    assert!(has(&c, IssueCode::IndexChanged, Some("emb"), "Euclid"));
    let script = ddl("qdrant", &c.tables);
    assert_eq!(
        payload_indexes(&script, "notes"),
        [("id".to_string(), json!("integer"))],
        "{script}"
    );
    assert_eq!(
        create_body(&script, "notes")["vectors"],
        json!({"emb": {"size": 3, "distance": "Euclid"}}),
        "{script}"
    );

    // A composite key: in the payload, indexed; new UUIDs.
    let t = table(
        "ventas",
        vec![
            not_null(col("id", "integer")),
            not_null(col("linea", "smallint")),
            col("monto", "numeric(12,2)"),
        ],
        &["id", "linea"],
        vec![],
    );
    let c = convert(&[t], "postgres", "qdrant", &Options::default()).unwrap();
    let v = &c.tables[0];
    assert_eq!(v.columns[0].name, "id");
    assert_eq!(ty(v, "id"), "uuid");
    assert_eq!(v.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(target_of(&c, "id"), "payload.id");
    assert_eq!(target_of(&c, "linea"), "linea");
    // The new id has no source: the copy leaves it to Qdrant's new UUID.
    assert!(c
        .columns
        .iter()
        .any(|m| m.column.is_empty() && m.target_column == "id"));
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "UUID"));
    assert_eq!(
        c.issues
            .iter()
            .find(|i| i.code == IssueCode::PrimaryKeyDropped)
            .map(|i| i.severity),
        Some(Severity::Warning)
    );
    assert_eq!(
        index_on(v, "payload.id", false).kind.as_deref(),
        Some("integer")
    );
    assert_eq!(index_on(v, "linea", false).kind.as_deref(), Some("integer"));
    let script = ddl("qdrant", &c.tables);
    assert_eq!(
        payload_indexes(&script, "ventas")
            .into_iter()
            .map(|(f, _)| f)
            .collect::<Vec<_>>(),
        ["id", "linea"],
        "{script}"
    );

    // A text key and no key at all.
    let t = table(
        "paises",
        vec![not_null(col("codigo", "character varying(3)"))],
        &["codigo"],
        vec![],
    );
    let c = convert(&[t], "postgres", "qdrant", &Options::default()).unwrap();
    assert_eq!(ty(&c.tables[0], "id"), "uuid");
    assert_eq!(
        index_on(&c.tables[0], "codigo", false).kind.as_deref(),
        Some("keyword")
    );
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "codigo"));
    let t = table("log", vec![col("linea", "text")], &[], vec![]);
    let c = convert(&[t], "postgres", "qdrant", &Options::default()).unwrap();
    assert_eq!(ty(&c.tables[0], "id"), "uuid");
    assert!(has(&c, IssueCode::PrimaryKeyAdded, None, "UUID"));
    ddl("qdrant", &c.tables);
}

/// Other engines' vectors: an element Qdrant lacks is stored as float32
/// (a loss only for float64 and int32), a bit vector searched by Hamming
/// is searched by Manhattan (the same distance on 0 and 1), Jaccard has
/// no counterpart, a flat index stays exact, quantization is Qdrant's, and
/// a vector without a dimension is a payload list.
#[test]
fn vectors_from_other_engines() {
    let ora = TableSchema {
        name: "EMB".into(),
        columns: vec![
            not_null(col("ID", "NUMBER(10)")),
            col("V64", "VECTOR(3, FLOAT64)"),
            col("V8", "VECTOR(3, INT8)"),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["ID".into()],
        }),
        indexes: vec![vector_index(
            "EMB_V64",
            "V64",
            Some("VECTOR"),
            vix(Some("hnsw"), Some("l2"), &[]),
        )],
        ..Default::default()
    };
    let c = convert(&[ora], "oracle", "qdrant", &Options::default()).unwrap();
    let t = &c.tables[0];
    // Oracle's upper-case names folded, as in the other JSON engines.
    assert_eq!(t.name, "emb");
    assert_eq!(ty(t, "id"), "integer");
    assert_eq!(target_of(&c, "ID"), "id");
    assert_eq!(ty(t, "v64"), "vector(3)");
    assert_eq!(
        severity_of(&c, IssueCode::PrecisionLoss, "V64"),
        Some(Severity::Loss)
    );
    assert_eq!(ty(t, "v8"), "vector(3)");
    assert_eq!(
        severity_of(&c, IssueCode::TypeChanged, "V8"),
        Some(Severity::Info)
    );
    ddl("qdrant", &c.tables);

    // pgvector bits: Hamming → Manhattan; Jaccard left out.
    let bits = table(
        "fp",
        vec![
            not_null(col("id", "integer")),
            col("a", "bit(16)"),
            col("b", "bit(16)"),
        ],
        &["id"],
        vec![
            vector_index(
                "fp_a",
                "a",
                Some("hnsw"),
                vix(Some("hnsw"), Some("hamming"), &[]),
            ),
            vector_index(
                "fp_b",
                "b",
                Some("hnsw"),
                vix(Some("hnsw"), Some("jaccard"), &[]),
            ),
        ],
    );
    let c = convert(&[bits], "postgres", "qdrant", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "a"), "vector(16)");
    assert!(has(&c, IssueCode::TypeApproximated, Some("a"), "bits"));
    assert_eq!(
        index_on(t, "a", true)
            .vector
            .as_ref()
            .unwrap()
            .metric
            .as_deref(),
        Some("l1")
    );
    assert!(has(&c, IssueCode::IndexChanged, Some("fp_a"), "hamming"));
    assert!(has(&c, IssueCode::IndexDropped, Some("fp_b"), "jaccard"));
    let body = create_body(&ddl("qdrant", &c.tables), "fp");
    assert_eq!(body["vectors"]["a"]["distance"], json!("Manhattan"));
    // `b` lost its index: Euclid by default (its 0 and 1 stay 0 and 1;
    // Cosine would store them normalized), said.
    assert_eq!(body["vectors"]["b"]["distance"], json!("Euclid"));
    assert!(has(&c, IssueCode::IndexChanged, Some("b"), "Euclid"));

    // Elasticsearch: a flat index stays exact (no graph); quantization.
    let es = TableSchema {
        kind: "index".into(),
        name: "docs".into(),
        columns: vec![
            col("emb", "dense_vector(4)"),
            col("q", "dense_vector(4)"),
            col("byte", "dense_vector(4, byte)"),
        ],
        indexes: vec![
            vector_index("emb", "emb", None, vix(Some("flat"), Some("cosine"), &[])),
            vector_index(
                "q",
                "q",
                None,
                vix(Some("hnsw"), Some("ip"), &[("quantization", "int4")]),
            ),
            vector_index("byte", "byte", None, vix(Some("hnsw"), Some("l2"), &[])),
        ],
        ..Default::default()
    };
    let c = convert(&[es], "elasticsearch", "qdrant", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(
        index_on(t, "emb", true)
            .vector
            .as_ref()
            .unwrap()
            .algorithm
            .as_deref(),
        Some("flat")
    );
    let q = index_on(t, "q", true).vector.as_ref().unwrap();
    assert_eq!(
        q.params.get("quantization").map(String::as_str),
        Some("int8")
    );
    assert!(has(&c, IssueCode::IndexChanged, Some("q"), "int4"));
    assert_eq!(ty(t, "byte"), "vector(4)");
    let body = create_body(&ddl("qdrant", &c.tables), "docs");
    assert_eq!(body["vectors"]["emb"]["hnsw_config"], json!({"m": 0}));
    assert_eq!(
        body["vectors"]["q"]["quantization_config"],
        json!({"scalar": {"type": "int8"}})
    );
    assert_eq!(body["vectors"]["q"]["distance"], json!("Dot"));

    // No dimension: a list of numbers in the payload, without its index.
    let mongo = TableSchema {
        kind: "collection".into(),
        name: "items".into(),
        columns: vec![not_null(col("_id", "objectId")), col("emb", "vector")],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["_id".into()],
        }),
        indexes: vec![vector_index(
            "items_emb",
            "emb",
            Some("vectorSearch"),
            vix(None, Some("cosine"), &[]),
        )],
        ..Default::default()
    };
    let c = convert(&[mongo], "mongodb", "qdrant", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "emb"), "float");
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("emb"),
        "dimensión"
    ));
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("items_emb"),
        "dimensión"
    ));
    assert!(t.indexes.iter().all(|i| i.vector.is_none()));
    ddl("qdrant", &c.tables);
}

// ---- against a real Qdrant -------------------------------------------------

type S = Box<dyn Session>;

const COLLECTION: &str = "dbine_conv_docs";

async fn qdrant() -> Option<S> {
    let Ok(url) = std::env::var("DBINE_TEST_QDRANT_URL") else {
        eprintln!("DBINE_TEST_QDRANT_URL no está definida: se saltea");
        return None;
    };
    let cfg = ConnectionConfig {
        driver: "qdrant".into(),
        host: url,
        ..Default::default()
    };
    let d = dbine_drivers::find("qdrant").unwrap();
    Some(d.connect(&cfg, None).await.expect("qdrant"))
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
    if let Some(mut s) = qdrant().await {
        common::exec_quiet(&mut s, &[&format!("DELETE /collections/{COLLECTION}")]).await;
    }
}

async fn scenario() {
    let mut s = qdrant().await.unwrap();
    let mut src = pg_docs();
    src.name = COLLECTION.into();
    let c = convert(&[src], "postgres", "qdrant", &Options::default()).unwrap();
    for script in common::target_ddl("qdrant", &c.tables) {
        run(&mut s, &script).await;
    }
    // A point as a migration loads it: the payload's values as the source
    // driver reads them (dates and timestamps as text), the vectors as JSON.
    let embedding: Vec<f32> = (0..768).map(|i| (i % 7) as f32 / 7.0).collect();
    run(
        &mut s,
        &format!(
            "PUT /collections/{COLLECTION}/points?wait=true\n{}",
            json!({"points": [{
                "id": 1,
                "payload": {"title": "uno", "lang": "es", "day": "2024-01-31",
                            "created": "2024-01-31T13:45:00.123456+00:00", "price": 12.5},
                "vector": {"embedding": embedding, "thumb": [0.5, 0.25, 0.0, 1.0],
                           "sp": {"indices": [3, 7], "values": [0.5, 0.25]}}
            }]})
        ),
    )
    .await;
    // The payload indexes take those values: a range on the date finds it.
    let out = run(
        &mut s,
        &format!(
            "POST /collections/{COLLECTION}/points/count\n{}",
            json!({"exact": true, "filter": {"must": [
                {"key": "day", "range": {"gte": "2024-01-31T00:00:00Z", "lt": "2024-02-01T00:00:00Z"}},
                {"key": "lang", "match": {"value": "es"}}
            ]}})
        ),
    )
    .await;
    assert_eq!(out.results[0].rows[0][0], json!(1), "{:?}", out.results);

    // Read back: what the conversion made, as Qdrant reports it.
    let back = common::read(&mut s, &[COLLECTION]).await;
    let t = back.first().expect("the collection is read back");
    assert_eq!(common::col(t, "embedding").data_type, "vector(768)");
    assert_eq!(common::col(t, "thumb").data_type, "vector(4, float16)");
    assert_eq!(common::col(t, "sp").data_type, "sparse_vector");
    let e = index_on(t, "embedding", true).vector.as_ref().unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    assert_eq!(
        e.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    assert_eq!(
        index_on(t, "thumb", true)
            .vector
            .as_ref()
            .unwrap()
            .metric
            .as_deref(),
        Some("l2")
    );
    for (field, kind) in [
        ("title", "keyword"),
        ("lang", "keyword"),
        ("day", "datetime"),
    ] {
        assert_eq!(
            index_on(t, field, false).kind.as_deref(),
            Some(kind),
            "{field}"
        );
    }

    // And on to PostgreSQL: the vectors and the indexed fields' types.
    let pg = convert(&back, "qdrant", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "embedding"), "vector(768)");
    assert_eq!(ty(p, "thumb"), "halfvec(4)");
    assert_eq!(ty(p, "sp"), "sparsevec");
    assert_eq!(ty(p, "day"), "timestamp(6) with time zone");
    assert_eq!(ty(p, "title"), "text");
    ddl("postgres", &pg.tables);
}

#[tokio::test]
#[ignore]
async fn live_pgvector_into_qdrant_and_back() {
    if std::env::var("DBINE_TEST_QDRANT_URL").is_err() {
        eprintln!("DBINE_TEST_QDRANT_URL not set; skipping");
        return;
    }
    cleanup().await;
    let outcome = tokio::spawn(scenario()).await;
    cleanup().await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
