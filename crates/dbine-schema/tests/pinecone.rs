//! Conversions into and out of Pinecone: an index is the table and a record
//! is a row, with `id` (the record's id, a text), its metadata's keys, one
//! dense vector (`values`) and at most one sparse vector (`sparse_values`),
//! searched by one metric for the whole index.
//!
//! Tables are spelled the way each driver's `database_schema` reports them,
//! and the target driver's own DDL has to take what the conversion gives.
//! The migration against Pinecone Local, through the app, is in
//! src-tauri/src/commands/migration_vector_live_tests.rs.

mod common;

use dbine_driver::{ColumnDef, IndexDef, KeyDef, TableSchema, VectorIndex};
use dbine_schema::{convert, Conversion, IssueCode, Options, Severity};
use serde_json::{json, Value};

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

fn column<'a>(t: &'a TableSchema, c: &str) -> &'a ColumnDef {
    t.columns
        .iter()
        .find(|x| x.name == c)
        .unwrap_or_else(|| panic!("no column {c} in {}: {:?}", t.name, t.columns))
}

fn ty<'a>(t: &'a TableSchema, c: &str) -> &'a str {
    &column(t, c).data_type
}

fn names(t: &TableSchema) -> Vec<&str> {
    t.columns.iter().map(|c| c.name.as_str()).collect()
}

/// The vector indexes and the filterable fields: `(column, metric)`, the
/// metric `None` for a metadata field.
fn indexes(t: &TableSchema) -> Vec<(String, Option<String>)> {
    t.indexes
        .iter()
        .map(|i| {
            (
                i.columns.join(","),
                i.vector.as_ref().and_then(|v| v.metric.clone()),
            )
        })
        .collect()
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

fn target_of<'a>(c: &'a Conversion, source: &str) -> &'a str {
    c.columns
        .iter()
        .find(|m| m.column == source)
        .map(|m| m.target_column.as_str())
        .unwrap_or_else(|| panic!("no mapping of {source}: {:?}", c.columns))
}

fn ddl(driver: &str, tables: &[TableSchema]) -> String {
    common::target_ddl(driver, tables).join("\n\n")
}

/// The body of the Pinecone script's `POST /indexes` (or create-for-model).
fn create_body(script: &str) -> Value {
    let (_, rest) = script
        .split_once("\nPOST /indexes")
        .or_else(|| script.strip_prefix("POST /indexes").map(|r| ("", r)))
        .unwrap_or_else(|| panic!("no create:\n{script}"));
    let body = rest.split_once('\n').unwrap().1;
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {script}"))
}

fn pinecone(tables: &[TableSchema], from: &str) -> Conversion {
    convert(tables, from, "pinecone", &Options::default()).unwrap()
}

/// A pgvector table as the PostgreSQL driver reads it: a dense vector with
/// HNSW, a half-precision one with IVFFlat, a sparse one, a text column
/// named like Pinecone's vectors and the usual metadata.
fn pg_docs() -> TableSchema {
    table(
        "Docs_2026",
        vec![
            not_null(col("doc_id", "bigint")),
            col("title", "character varying(200)"),
            col("lang", "character(2)"),
            col("price", "numeric(10,2)"),
            col("stock", "integer"),
            col("big", "bigint"),
            col("ratio", "double precision"),
            col("published", "boolean"),
            col("created", "timestamp with time zone"),
            col("day", "date"),
            col("ref", "uuid"),
            col("tags", "text[]"),
            col("nums", "integer[]"),
            col("meta", "jsonb"),
            col("values", "text"),
            col("embedding", "vector(768)"),
            col("sp", "sparsevec(30000)"),
        ],
        &["doc_id"],
        vec![
            vector_index(
                "docs_embedding_idx",
                "embedding",
                Some("hnsw"),
                vix(
                    Some("hnsw"),
                    Some("ip"),
                    &[("m", "16"), ("ef_construction", "64")],
                ),
            ),
            vector_index(
                "docs_sp_idx",
                "sp",
                Some("hnsw"),
                vix(Some("hnsw"), Some("ip"), &[]),
            ),
            index("docs_title_key", &["title"], true),
            index("docs_lang_day_idx", &["lang", "day"], false),
        ],
    )
}

/// pgvector → Pinecone: the key is the record id (a text), the dense vector
/// is `values` with its metric, the sparse one is `sparse_values` next to
/// it (by dot product; a second dense vector makes a document index, see
/// `several_vectors_go_into_a_document_index`), the metadata takes Pinecone's types and the
/// ordinary indexes become the fields indexed for filtering. The Pinecone
/// driver's script takes it.
#[test]
fn pgvector_table_into_a_pinecone_index() {
    let c = pinecone(&[pg_docs()], "postgres");
    let t = &c.tables[0];
    // A name Pinecone takes: lower case, digits and hyphens.
    assert_eq!(
        (t.kind.as_str(), t.name.as_str()),
        ("collection", "docs-2026")
    );
    assert!(has(&c, IssueCode::IdentifierRenamed, None, "docs-2026"));
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(target_of(&c, "doc_id"), "id");
    assert_eq!(target_of(&c, "embedding"), "values");
    assert_eq!(target_of(&c, "sp"), "sparse_values");
    assert_eq!(target_of(&c, "values"), "metadata.values");
    assert!(!column(t, "id").nullable);
    for (name, expected) in [
        ("id", "string"),
        ("title", "string"),
        ("lang", "string"),
        ("price", "number"),
        ("stock", "number"),
        ("big", "number"),
        ("ratio", "number"),
        ("published", "boolean"),
        ("created", "string"),
        ("day", "string"),
        ("ref", "string"),
        ("tags", "list"),
        ("nums", "string"),
        ("meta", "string"),
        ("metadata.values", "string"),
        ("values", "vector(768)"),
        ("sparse_values", "sparse_vector"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    // The id is a text; numbers are 64-bit floats; dates are text.
    assert!(has(&c, IssueCode::TypeChanged, Some("doc_id"), "texto"));
    assert_eq!(
        severity_of(&c, IssueCode::RangeLoss, "big"),
        Some(Severity::Loss)
    );
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("created"),
        "texto"
    ));
    assert!(has(&c, IssueCode::TypeApproximated, Some("meta"), "texto"));
    assert!(has(&c, IssueCode::TypeApproximated, Some("nums"), "texto"));

    // One vector index: the dense vector's, by dot product (with the sparse
    // vector next to it Pinecone takes only dotproduct). Pinecone picks its
    // algorithm: HNSW's parameters are said to go.
    assert_eq!(
        indexes(t),
        [
            ("values".to_string(), Some("ip".to_string())),
            ("title".to_string(), None),
            ("lang".to_string(), None),
            ("day".to_string(), None),
        ]
    );
    let v = t.indexes[0].vector.as_ref().unwrap();
    assert!(v.algorithm.is_none() && v.params.is_empty(), "{v:?}");
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_embedding_idx"),
        "algoritmo"
    ));
    // The sparse vector's index isn't needed, said.
    assert_eq!(
        severity_of(&c, IssueCode::IndexDropped, "docs_sp_idx"),
        Some(Severity::Info)
    );
    // Filterable fields: unique made plain, a two-column index one per field.
    assert!(t.indexes.iter().all(|i| !i.unique));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_title_key"),
        "únicos"
    ));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_lang_day_idx"),
        "lang, day"
    ));
    // Only the declared fields can be filtered: the others are said.
    assert!(c.issues.iter().any(|i| i.code == IssueCode::IndexChanged
        && i.object.is_none()
        && i.message.contains("(title, lang, day)")
        && i.message.contains("price")));
    // Every record of a dense index has its vector.
    assert!(!column(t, "values").nullable);
    assert!(column(t, "sparse_values").nullable);
    assert!(has(
        &c,
        IssueCode::NullabilityChanged,
        Some("embedding"),
        "nulo"
    ));

    // The Pinecone driver's script.
    let script = ddl("pinecone", &c.tables);
    let body = create_body(&script);
    assert_eq!(body["name"], "docs-2026", "{script}");
    assert_eq!(body["dimension"], 768, "{script}");
    assert_eq!(body["metric"], "dotproduct", "{script}");
    assert_eq!(body["vector_type"], "dense", "{script}");
    assert_eq!(
        body["spec"]["serverless"]["schema"]["fields"],
        json!({"title": {"filterable": true}, "lang": {"filterable": true}, "day": {"filterable": true}}),
        "{script}"
    );
}

/// A cosine index of a dense vector next to a sparse one: Pinecone keeps
/// both only by dot product, said (unit vectors rank the same).
#[test]
fn a_hybrid_index_is_by_dot_product() {
    let t = table(
        "hybrid",
        vec![
            not_null(col("id", "text")),
            col("emb", "vector(3)"),
            col("terms", "sparsevec(100)"),
        ],
        &["id"],
        vec![vector_index(
            "hybrid_emb_idx",
            "emb",
            Some("hnsw"),
            vix(Some("hnsw"), Some("cosine"), &[]),
        )],
    );
    let c = pinecone(&[t], "postgres");
    let h = &c.tables[0];
    assert_eq!(names(h), ["id", "values", "sparse_values"]);
    assert_eq!(indexes(h), [("values".to_string(), Some("ip".to_string()))]);
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("hybrid_emb_idx"),
        "dotproduct"
    ));
    // A text key needs nothing said about its type.
    assert!(!has(&c, IssueCode::TypeChanged, Some("id"), ""));
    assert_eq!(
        create_body(&ddl("pinecone", &c.tables))["metric"],
        "dotproduct"
    );
}

/// A dense vector without a vector index gets euclidean, which keeps the
/// values as they come; said. (The designer's own default stays cosine.)
#[test]
fn a_vector_without_an_index_gets_euclidean() {
    let t = table(
        "plain",
        vec![not_null(col("id", "integer")), col("emb", "vector(3)")],
        &["id"],
        vec![],
    );
    let c = pinecone(&[t], "postgres");
    let p = &c.tables[0];
    assert_eq!(indexes(p), [("values".to_string(), Some("l2".to_string()))]);
    assert!(has(&c, IssueCode::IndexChanged, Some("emb"), "euclidean"));
    let body = create_body(&ddl("pinecone", &c.tables));
    assert_eq!(body["metric"], "euclidean");
    // Without filterable fields declared, Pinecone indexes every field.
    assert!(body["spec"]["serverless"].get("schema").is_none(), "{body}");
}

/// A sparse vector alone is a sparse index, searched only by dot product;
/// an index by another distance is said to search differently.
#[test]
fn a_sparse_index() {
    let t = table(
        "terms",
        vec![not_null(col("id", "text")), col("bag", "sparsevec(1000)")],
        &["id"],
        vec![vector_index(
            "terms_bag_idx",
            "bag",
            Some("hnsw"),
            vix(Some("hnsw"), Some("l2"), &[]),
        )],
    );
    let c = pinecone(&[t], "postgres");
    let s = &c.tables[0];
    assert_eq!(names(s), ["id", "sparse_values"]);
    assert_eq!(ty(s, "sparse_values"), "sparse_vector");
    // Alone, the sparse vector is in every record.
    assert!(!column(s, "sparse_values").nullable);
    assert_eq!(
        indexes(s),
        [("sparse_values".to_string(), Some("ip".to_string()))]
    );
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("terms_bag_idx"),
        "dotproduct"
    ));
    // Pinecone keeps no dimension for sparse vectors.
    assert!(has(&c, IssueCode::TypeChanged, Some("bag"), "1000"));
    let body = create_body(&ddl("pinecone", &c.tables));
    assert_eq!(
        (body["vector_type"].clone(), body["metric"].clone()),
        (json!("sparse"), json!("dotproduct"))
    );
}

/// The record id: a key of one column is the id (renamed `id`, kept as
/// text); any other key stays in the metadata, filterable, and each record
/// gets a new UUID; a column named `id` that isn't the key goes to the
/// metadata as `metadata.id`.
#[test]
fn record_ids_from_the_key() {
    let t = table(
        "notes",
        vec![
            not_null(col("note_id", "uuid")),
            col("id", "integer"),
            col("emb", "vector(3)"),
        ],
        &["note_id"],
        vec![index("notes_id_idx", &["id"], false)],
    );
    let c = pinecone(&[t], "postgres");
    let n = &c.tables[0];
    assert_eq!(n.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(ty(n, "id"), "string");
    assert_eq!(target_of(&c, "note_id"), "id");
    assert_eq!(target_of(&c, "id"), "metadata.id");
    assert_eq!(ty(n, "metadata.id"), "number");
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
        "metadata.id"
    ));
    assert!(indexes(n).contains(&("metadata.id".to_string(), None)));
    let body = create_body(&ddl("pinecone", &c.tables));
    assert_eq!(
        body["spec"]["serverless"]["schema"]["fields"],
        json!({"id": {"filterable": true}})
    );

    // A composite key: in the metadata, filterable; new UUIDs.
    let t = table(
        "ventas",
        vec![
            not_null(col("id", "integer")),
            not_null(col("linea", "smallint")),
            col("emb", "vector(2)"),
        ],
        &["id", "linea"],
        vec![],
    );
    let c = pinecone(&[t], "postgres");
    let v = &c.tables[0];
    assert_eq!(names(v), ["id", "metadata.id", "linea", "values"]);
    assert_eq!(ty(v, "id"), "string");
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "UUID nuevo"));
    assert!(indexes(v).contains(&("metadata.id".to_string(), None)));
    assert!(indexes(v).contains(&("linea".to_string(), None)));
    // No key: each record gets a new UUID, said.
    let t = table(
        "logs",
        vec![col("msg", "text"), col("emb", "vector(2)")],
        &[],
        vec![],
    );
    let c = pinecone(&[t], "postgres");
    assert_eq!(names(&c.tables[0]), ["id", "msg", "values"]);
    assert!(has(&c, IssueCode::PrimaryKeyAdded, None, "UUID"));
}

/// Vectors of other engines: the indexed one is the index's (one dense
/// vector per record), a distance Pinecone lacks leaves the vector with
/// euclidean, bits searched by Hamming are searched by euclidean (the same
/// order on 0s and 1s), elements are float32 (a loss for float64), and a
/// vector without a dimension stays in the metadata as text.
#[test]
fn vectors_from_other_engines() {
    // Qdrant: two dense vectors; the second stays in the metadata.
    let mut q = table(
        "docs",
        vec![
            not_null(col("id", "integer")),
            col("title", "keyword"),
            col("text", "vector(4)"),
            col("image", "vector(3, uint8)"),
        ],
        &["id"],
        vec![
            vector_index("text", "text", None, vix(Some("hnsw"), Some("cosine"), &[])),
            vector_index("image", "image", None, vix(Some("hnsw"), Some("ip"), &[])),
        ],
    );
    q.kind = "collection".into();
    q.schema = None;
    // Two dense vectors: a document index (API 2026-07), each searchable.
    let c = pinecone(&[q], "qdrant");
    let d = &c.tables[0];
    assert_eq!(d.options.get("api").map(String::as_str), Some("documents"));
    assert_eq!(names(d), ["_id", "title", "text", "image"]);
    assert_eq!(
        indexes(d),
        [
            ("text".to_string(), Some("cosine".to_string())),
            ("image".to_string(), Some("ip".to_string()))
        ]
    );

    // A distance Pinecone doesn't have: the index goes, euclidean stays.
    let t = table(
        "l1",
        vec![not_null(col("id", "text")), col("emb", "vector(3)")],
        &["id"],
        vec![vector_index(
            "l1_emb_idx",
            "emb",
            Some("hnsw"),
            vix(Some("hnsw"), Some("l1"), &[]),
        )],
    );
    let c = pinecone(&[t], "postgres");
    assert!(has(&c, IssueCode::IndexDropped, Some("l1_emb_idx"), "l1"));
    assert_eq!(
        indexes(&c.tables[0]),
        [("values".to_string(), Some("l2".to_string()))]
    );

    // Bits by Hamming: euclidean, said.
    let t = table(
        "bits",
        vec![not_null(col("id", "text")), col("b", "bit(16)")],
        &["id"],
        vec![vector_index(
            "bits_b_idx",
            "b",
            Some("hnsw"),
            vix(Some("hnsw"), Some("hamming"), &[]),
        )],
    );
    let c = pinecone(&[t], "postgres");
    let b = &c.tables[0];
    assert_eq!(ty(b, "values"), "vector(16)");
    assert_eq!(
        indexes(b)[0],
        ("values".to_string(), Some("l2".to_string()))
    );
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("bits_b_idx"),
        "hamming"
    ));

    // float64 elements are float32 here: a loss.
    let t = table(
        "wide",
        vec![
            not_null(col("id", "VARCHAR2(10)")),
            col("emb", "VECTOR(3, FLOAT64)"),
        ],
        &["id"],
        vec![],
    );
    let c = pinecone(&[t], "oracle");
    assert_eq!(ty(&c.tables[0], "values"), "vector(3)");
    assert_eq!(
        severity_of(&c, IssueCode::PrecisionLoss, "emb"),
        Some(Severity::Loss)
    );

    // No dimension: no index can hold it; in the metadata as text.
    let t = table(
        "nodim",
        vec![
            not_null(col("id", "text")),
            col("emb", "vector(3)"),
            col("raw", "vector"),
        ],
        &["id"],
        vec![],
    );
    let c = pinecone(&[t], "postgres");
    let n = &c.tables[0];
    assert_eq!(names(n), ["id", "values", "metadata.raw"]);
    assert_eq!(ty(n, "metadata.raw"), "string");
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("raw"),
        "dimensión"
    ));
    ddl("pinecone", &c.tables);
}

/// A table without a vector can't be an index: said, as what the user has
/// to decide (Pinecone keeps a vector per record).
#[test]
fn a_table_without_vectors_is_said() {
    let t = table(
        "people",
        vec![not_null(col("id", "integer")), col("name", "text")],
        &["id"],
        vec![],
    );
    let c = pinecone(&[t], "postgres");
    assert!(c
        .issues
        .iter()
        .any(|i| i.severity == Severity::Dropped && i.message.contains("vector")));
}

/// A Pinecone index as the driver's `database_schema` reads it.
fn pinecone_movies() -> TableSchema {
    let opts = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    TableSchema {
        kind: "collection".into(),
        name: "movies".into(),
        columns: vec![
            not_null(col("id", "string")),
            col("genre", "string"),
            col("year", "number"),
            col("tags", "list"),
            col("seen", "boolean"),
            col("metadata.score", "string"),
            not_null(col("values", "vector(4)")),
            col("sparse_values", "sparse_vector"),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            vector_index("values", "values", None, vix(None, Some("ip"), &[])),
            index("genre", &["genre"], false),
        ],
        options: opts(&[
            ("spec", "serverless"),
            ("cloud", "aws"),
            ("region", "us-east-1"),
            ("deletion_protection", "disabled"),
        ]),
        ..Default::default()
    }
}

/// Pinecone → PostgreSQL: the metadata's types, the dense vector with an
/// HNSW index by its metric, the sparse vector as `sparsevec`; Pinecone's
/// own options are said. Pinecone → Pinecone keeps it all.
#[test]
fn pinecone_index_into_postgres() {
    let c = convert(
        &[pinecone_movies()],
        "pinecone",
        "postgres",
        &Options::default(),
    )
    .unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "text"),
        ("genre", "text"),
        ("year", "double precision"),
        ("tags", "text[]"),
        ("seen", "boolean"),
        ("metadata.score", "text"),
        ("values", "vector(4)"),
        ("sparse_values", "sparsevec"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    let v = t
        .indexes
        .iter()
        .find(|i| i.vector.is_some())
        .and_then(|i| i.vector.as_ref())
        .unwrap();
    assert_eq!(v.metric.as_deref(), Some("ip"));
    assert!(t
        .indexes
        .iter()
        .any(|i| i.vector.is_none() && i.columns == ["genre"]));
    assert!(has(&c, IssueCode::OptionDropped, Some("spec"), ""));
    let script = ddl("postgres", &c.tables);
    assert!(script.contains("vector_ip_ops"), "{script}");

    // Within Pinecone nothing changes.
    let same = convert(
        &[pinecone_movies()],
        "pinecone",
        "pinecone",
        &Options::default(),
    )
    .unwrap();
    let back = &same.tables[0];
    let src = pinecone_movies();
    assert_eq!(back.columns, src.columns);
    assert_eq!(back.indexes, src.indexes);
    assert_eq!(back.primary_key, src.primary_key);
    assert_eq!(back.options, src.options);
    assert_eq!(back.name, "movies");
    let body = create_body(&ddl("pinecone", &same.tables));
    assert_eq!(body["metric"], "dotproduct");
    assert_eq!(body["dimension"], 4);
}

/// What Pinecone holds as a target.
#[test]
fn what_pinecone_holds() {
    let d = dbine_schema::dialect::for_driver("pinecone").expect("a dialect for pinecone");
    let c = d.caps();
    assert!(c.indexes && c.vector_indexes && c.vectors);
    assert!(!c.foreign_keys && !c.defaults && !c.nullability && !c.comments);
    assert!(!c.auto_increment && !c.partial_indexes && !c.supports_include);
    assert!(d.target_refusal("pinecone").is_none());
}

/// A table with more vectors than a vector index holds: a document index,
/// each vector its own field with its own metric, the key as `_id`, and the
/// rest metadata (every field filterable there).
#[test]
fn several_vectors_go_into_a_document_index() {
    let t = table(
        "Docs",
        vec![
            not_null(col("id", "bigint")),
            col("title", "text"),
            col("_internal", "text"),
            col("emb", "vector(3)"),
            col("img", "vector(4)"),
            col("kw", "sparsevec(10)"),
            col("huge", "vector(30000)"),
        ],
        &["id"],
        vec![
            vector_index(
                "docs_emb_idx",
                "emb",
                Some("hnsw"),
                vix(Some("hnsw"), Some("cosine"), &[]),
            ),
            index("docs_title_idx", &["title"], false),
        ],
    );
    let c = pinecone(&[t], "postgres");
    let d = &c.tables[0];
    assert_eq!(d.name, "docs");
    assert_eq!(d.options.get("api").map(String::as_str), Some("documents"));
    assert_eq!(
        names(d),
        ["_id", "title", "internal", "emb", "img", "kw", "huge"]
    );
    assert_eq!(ty(d, "_id"), "string");
    assert_eq!(ty(d, "emb"), "vector(3)");
    assert_eq!(ty(d, "kw"), "sparse_vector");
    assert_eq!(ty(d, "huge"), "string");
    assert_eq!(d.primary_key.as_ref().unwrap().columns, ["_id"]);
    assert_eq!(target_of(&c, "id"), "_id");
    assert_eq!(
        indexes(d),
        [
            ("emb".to_string(), Some("cosine".to_string())),
            ("img".to_string(), Some("l2".to_string())),
            ("kw".to_string(), Some("ip".to_string()))
        ]
    );
    assert!(has(
        &c,
        IssueCode::TableChanged,
        None,
        "índice de documentos"
    ));
    assert!(has(&c, IssueCode::IndexChanged, Some("img"), "euclidean"));
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_title_idx"),
        "filtra"
    ));
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("_internal"),
        "internal"
    ));
    // The driver makes it: every vector declared, the rest metadata.
    let body = create_body(&ddl("pinecone", &c.tables));
    let fields = &body["schema"]["fields"];
    assert_eq!(
        fields["emb"],
        json!({"type": "dense_vector", "dimension": 3, "metric": "cosine"})
    );
    assert_eq!(fields["img"]["metric"], "euclidean");
    assert_eq!(fields["kw"], json!({"type": "sparse_vector"}));
    assert!(fields.get("title").is_none() && fields.get("_id").is_none());
    assert!(body.get("dimension").is_none() && body.get("spec").is_none());
}
