//! Conversions into and out of Faiss: an index is `id` (the int64 key),
//! one `vector(n)` or `bit(n)` and the sidecar's fields, with the Faiss
//! index the vector index row says.
//!
//! The tables are spelled the way each driver's `database_schema` reports
//! them, and the Faiss driver's own DDL has to take what the conversion
//! gives. The last test makes the converted table in a folder under the
//! temp dir, reads it back and converts it to PostgreSQL; the folder goes
//! at the end, also when it fails.

mod common;

use dbine_driver::{ColumnDef, IndexDef, KeyDef, QueryOutcome, TableSchema, VectorIndex};
use dbine_schema::{convert, Conversion, IssueCode, Options};

fn col(name: &str, ty: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        data_type: ty.into(),
        nullable: true,
        ..Default::default()
    }
}

fn vix(algorithm: &str, metric: &str, params: &[(&str, &str)]) -> VectorIndex {
    VectorIndex {
        algorithm: Some(algorithm.into()),
        metric: Some(metric.into()),
        params: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

fn vindex(name: &str, column: &str, v: VectorIndex) -> IndexDef {
    IndexDef {
        name: name.into(),
        columns: vec![column.into()],
        kind: Some(v.algorithm.clone().unwrap_or_default()),
        vector: Some(v),
        ..Default::default()
    }
}

fn table(name: &str, columns: Vec<ColumnDef>, pk: &[&str], indexes: Vec<IndexDef>) -> TableSchema {
    TableSchema {
        kind: "table".into(),
        schema: None,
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

fn has(c: &Conversion, code: IssueCode, says: &str) -> bool {
    c.issues
        .iter()
        .any(|i| i.code == code && i.message.contains(says))
}

fn ty<'a>(t: &'a TableSchema, c: &str) -> &'a str {
    &common::col(t, c).data_type
}

/// A pgvector table as the PostgreSQL driver reads it.
fn pg_docs() -> TableSchema {
    table(
        "docs",
        vec![
            col("doc_id", "bigint"),
            col("id", "integer"),
            col("title", "character varying(200)"),
            col("price", "numeric(10,2)"),
            col("stock", "integer"),
            col("published", "boolean"),
            col("created", "timestamp with time zone"),
            col("meta", "jsonb"),
            col("embedding", "vector(768)"),
            col("thumb", "halfvec(4)"),
            col("sp", "sparsevec(300)"),
        ],
        &["doc_id"],
        vec![
            vindex(
                "docs_embedding_idx",
                "embedding",
                vix("hnsw", "cosine", &[("m", "16"), ("ef_construction", "64")]),
            ),
            vindex(
                "docs_thumb_idx",
                "thumb",
                vix("ivfflat", "l2", &[("lists", "100")]),
            ),
            IndexDef {
                name: "docs_title_key".into(),
                columns: vec!["title".into()],
                unique: true,
                ..Default::default()
            },
        ],
    )
}

/// pgvector → Faiss: the indexed vector is `vector`, its HNSW keeps `m`
/// and `ef_construction`, cosine becomes ip (said); the other vectors are
/// fields; the integer key is `id` and the old `id` column `source_id`; the
/// other indexes are left out. The Faiss driver's DDL takes it.
#[test]
fn pgvector_table_into_faiss() {
    let c = convert(&[pg_docs()], "postgres", "faiss", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "bigint"),
        ("source_id", "bigint"),
        ("title", "text"),
        ("price", "double"),
        ("stock", "bigint"),
        ("published", "boolean"),
        ("created", "text"),
        ("meta", "json"),
        ("vector", "vector(768)"),
        ("thumb", "json"),
        ("sp", "text"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    assert_eq!(t.indexes.len(), 1);
    let v = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(t.indexes[0].columns, ["vector"]);
    assert_eq!(v.algorithm.as_deref(), Some("hnsw"));
    assert_eq!(v.metric.as_deref(), Some("ip"));
    assert_eq!(v.params["m"], "16");
    assert_eq!(v.params["ef_construction"], "64");
    assert!(has(&c, IssueCode::IndexChanged, "producto interno"));
    assert!(has(&c, IssueCode::TypeChanged, "«thumb» queda como campo"));
    assert!(has(&c, IssueCode::IdentifierRenamed, "«doc_id»"));
    assert!(has(&c, IssueCode::IndexDropped, "docs_title_key"));
    let ddl = common::target_ddl("faiss", &c.tables).join("\n");
    assert!(ddl.contains("\"factory\": \"IDMap2,HNSW16,Flat\""), "{ddl}");
    assert!(ddl.contains("\"metric\": \"ip\""), "{ddl}");
    assert!(ddl.contains("\"efConstruction\": 64"), "{ddl}");
}

/// A vector without an index gets an exact Flat with L2; without a key of
/// one integer column, Faiss numbers by position; an IVF keeps its lists.
#[test]
fn defaults_for_a_bare_vector_and_a_text_key() {
    let t = table(
        "items",
        vec![col("code", "text"), col("v", "vector(8)")],
        &["code"],
        vec![],
    );
    let c = convert(&[t], "postgres", "faiss", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert!(t.primary_key.is_none());
    let v = t.indexes[0].vector.as_ref().unwrap();
    assert_eq!(v.algorithm.as_deref(), Some("flat"));
    assert_eq!(v.metric.as_deref(), Some("l2"));
    assert!(has(&c, IssueCode::PrimaryKeyDropped, "por posición"));
    let ddl = common::target_ddl("faiss", &c.tables).join("\n");
    assert!(ddl.contains("\"factory\": \"Flat\""), "{ddl}");
    let ivf = table(
        "lists",
        vec![col("id", "bigint"), col("v", "vector(8)")],
        &["id"],
        vec![vindex(
            "v_idx",
            "v",
            vix("ivfflat", "l2", &[("lists", "32")]),
        )],
    );
    let c = convert(&[ivf], "postgres", "faiss", &Options::default()).unwrap();
    let ddl = common::target_ddl("faiss", &c.tables).join("\n");
    assert!(ddl.contains("\"factory\": \"IVF32,Flat\""), "{ddl}");
}

/// Bits stay bits with Hamming; L1 stays on HNSW; a metric Faiss lacks
/// leaves the index out and the vector gets the Flat L2 default.
#[test]
fn bits_and_metrics() {
    let t = table(
        "b",
        vec![col("id", "bigint"), col("flags", "bit(64)")],
        &["id"],
        vec![vindex("f_idx", "flags", vix("hnsw", "hamming", &[]))],
    );
    let c = convert(&[t], "postgres", "faiss", &Options::default()).unwrap();
    assert_eq!(ty(&c.tables[0], "vector"), "bit(64)");
    let ddl = common::target_ddl("faiss", &c.tables).join("\n");
    assert!(ddl.contains("\"factory\": \"IDMap2,BHNSW32\""), "{ddl}");
    let t = table(
        "j",
        vec![col("id", "bigint"), col("v", "vector(4)")],
        &["id"],
        vec![vindex("j_idx", "v", vix("hnsw", "jaccard", &[]))],
    );
    let c = convert(&[t], "postgres", "faiss", &Options::default()).unwrap();
    let v = c.tables[0].indexes[0].vector.as_ref().unwrap();
    assert_eq!(v.algorithm.as_deref(), Some("flat"));
}

/// A folder under the temp dir, removed at the end.
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Faiss → PostgreSQL from what the Faiss driver reads in a folder of
/// indexes made by its own console, with the converted table made there
/// too and read back.
#[tokio::test]
async fn a_faiss_folder_round_trip() {
    let dir =
        Folder(std::env::temp_dir().join(format!("dbine-faiss-schema-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let d = dbine_drivers::find("faiss").unwrap();
    let cfg = dbine_driver::ConnectionConfig {
        driver: "faiss".into(),
        host: dir.0.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    let mut out = QueryOutcome::default();
    s.execute(
        "create src {\"factory\": \"IDMap2,HNSW8,Flat\", \"d\": 4, \"metric\": \"l2\"}\n\nadd src {\"ids\": [1], \"vectors\": [[1, 2, 3, 4]], \"fields\": [{\"t\": \"a\", \"n\": 2}]}",
        10,
        &mut out,
    )
    .await
    .unwrap();
    let schema = s.database_schema().await.unwrap();
    let c = convert(&schema, "faiss", "postgres", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "vector"), "vector(4)");
    assert_eq!(ty(t, "id"), "bigint");
    assert_eq!(ty(t, "t"), "text");
    let v = t.indexes.iter().find_map(|i| i.vector.as_ref()).unwrap();
    assert_eq!(v.algorithm.as_deref(), Some("hnsw"));
    assert_eq!(v.params.get("m").map(String::as_str), Some("8"));
    // Faiss → Faiss keeps the factory string.
    let same = convert(&schema, "faiss", "faiss", &Options::default()).unwrap();
    let mut copy = same.tables[0].clone();
    copy.name = "copia".into();
    let ddl = d
        .table_ddl(
            &copy,
            dbine_driver::DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap();
    s.execute(&ddl, 10, &mut QueryOutcome::default())
        .await
        .unwrap();
    let back = s.database_schema().await.unwrap();
    let copia = back.iter().find(|t| t.name == "copia").unwrap();
    assert_eq!(
        copia.options.get("factory").map(String::as_str),
        Some("IDMap2,HNSW8,Flat")
    );
}
