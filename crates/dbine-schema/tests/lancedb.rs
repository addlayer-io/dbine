//! Conversions into and out of LanceDB: a table is its Arrow schema, with
//! vectors as fixed-size lists (`FLOAT[n]`, `FLOAT16[n]`, `DOUBLE[n]`,
//! `UTINYINT[n]`), LanceDB's IVF vector indexes, its scalar and full-text
//! indexes and its unenforced primary key.
//!
//! The tables are spelled the way each driver's `database_schema` reports
//! them, and the LanceDB driver's own DDL has to take what the conversion
//! gives. The last test makes the converted table in a LanceDB folder under
//! the temp dir, reads it back and converts it to PostgreSQL; the folder
//! goes at the end, also when it fails.

mod common;

use dbine_driver::{ColumnDef, IndexDef, KeyDef, QueryOutcome, TableSchema, VectorIndex};
use dbine_schema::{convert, Conversion, IssueCode, Options, Severity};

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

fn ty<'a>(t: &'a TableSchema, c: &str) -> &'a str {
    &common::col(t, c).data_type
}

/// The index on column `c` alone (a vector index when `vector`).
fn index_on<'a>(t: &'a TableSchema, c: &str, vector: bool) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.columns == [c] && i.vector.is_some() == vector)
}

fn has(c: &Conversion, code: IssueCode, object: Option<&str>, says: &str) -> bool {
    c.issues.iter().any(|i| {
        i.code == code
            && (object.is_none() || i.object.as_deref() == object)
            && i.message.contains(says)
    })
}

/// A pgvector table as the PostgreSQL driver reads it: four vectors with
/// HNSW, IVFFlat, a Hamming HNSW on bits and none, a sparse one, and the
/// usual columns of a document table.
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
            col("flags", "bit(8)"),
            col("plain", "vector(3)"),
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
                "docs_flags_idx",
                "flags",
                Some("hnsw"),
                vix(Some("hnsw"), Some("hamming"), &[]),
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

/// pgvector → LanceDB: each vector is a fixed-size list of its element
/// (bits a byte each), HNSW becomes IVF_HNSW_SQ with its `m` and
/// `ef_construction`, IVFFlat IVF_FLAT with its lists, a vector without an
/// index gets L2, the sparse vector is text and loses its index; a unique
/// index is a plain one and one of two columns becomes two. The LanceDB
/// driver's DDL takes it.
#[test]
fn pgvector_table_into_lancedb() {
    let c = convert(&[pg_docs()], "postgres", "lancedb", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "BIGINT"),
        ("title", "VARCHAR"),
        ("body", "VARCHAR"),
        ("price", "DECIMAL(10,2)"),
        ("stock", "INT"),
        ("ratio", "DOUBLE"),
        ("published", "BOOLEAN"),
        ("created", "TIMESTAMPTZ"),
        ("day", "DATE"),
        ("ref", "VARCHAR"),
        ("tags", "VARCHAR[]"),
        ("meta", "VARCHAR"),
        ("embedding", "FLOAT[768]"),
        ("thumb", "FLOAT16[4]"),
        ("flags", "UTINYINT[8]"),
        ("plain", "FLOAT[3]"),
        ("sp", "VARCHAR"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    let e = index_on(t, "embedding", true).unwrap();
    let v = e.vector.as_ref().unwrap();
    assert_eq!(v.algorithm.as_deref(), Some("ivf_hnsw_sq"));
    assert_eq!(v.metric.as_deref(), Some("cosine"));
    assert_eq!(v.params["m"], "16");
    assert_eq!(v.params["ef_construction"], "64");
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_embedding_idx"),
        "IVF_HNSW_SQ"
    ));
    let th = index_on(t, "thumb", true).unwrap().vector.as_ref().unwrap();
    assert_eq!(th.algorithm.as_deref(), Some("ivf_flat"));
    assert_eq!(th.metric.as_deref(), Some("l2"));
    assert_eq!(th.params["lists"], "100");
    // Bytes: IVF_FLAT and Hamming, the index LanceDB builds on them.
    let f = index_on(t, "flags", true).unwrap().vector.as_ref().unwrap();
    assert_eq!(f.algorithm.as_deref(), Some("ivf_flat"));
    assert_eq!(f.metric.as_deref(), Some("hamming"));
    // No index in the source: L2, said.
    let p = index_on(t, "plain", true).unwrap().vector.as_ref().unwrap();
    assert_eq!(p.metric.as_deref(), Some("l2"));
    assert!(has(&c, IssueCode::IndexChanged, Some("plain"), "L2"));
    // The sparse vector is text and loses its index.
    assert!(index_on(t, "sp", true).is_none());
    assert!(has(&c, IssueCode::IndexDropped, Some("docs_sp_idx"), ""));
    // A unique index is a plain one; two columns, two indexes.
    let title = index_on(t, "title", false).unwrap();
    assert!(!title.unique);
    assert!(c.issues.iter().any(|i| i.severity == Severity::Warning
        && i.code == IssueCode::IndexChanged
        && i.message.contains("únicos")));
    assert!(index_on(t, "lang", false).is_some());
    assert!(index_on(t, "day", false).is_some());
    assert!(t.indexes.iter().all(|i| i.columns.len() == 1 && !i.unique));
    // The driver writes it, and its definition reads the same types back.
    let ddl = common::target_ddl("lancedb", &c.tables).join("\n");
    assert!(ddl.contains("\"embedding\" FLOAT[768]"), "{ddl}");
    assert!(
        ddl.contains("USING IVF_HNSW_SQ WITH (metric = 'cosine'"),
        "{ddl}"
    );
    assert!(
        ddl.contains("USING IVF_FLAT WITH (metric = 'l2', num_partitions = 100)"),
        "{ddl}"
    );
    assert!(ddl.contains("PRIMARY KEY (\"id\")"), "{ddl}");
}

/// The distances LanceDB has: L1 has none, and Hamming is for vectors of
/// bytes only; the index is left out, with why.
#[test]
fn metrics_lancedb_lacks_leave_the_index_out() {
    let t = table(
        "items",
        vec![
            not_null(col("id", "bigint")),
            col("a", "vector(3)"),
            col("b", "vector(3)"),
        ],
        &["id"],
        vec![
            vector_index(
                "a_idx",
                "a",
                Some("hnsw"),
                vix(Some("hnsw"), Some("l1"), &[]),
            ),
            vector_index(
                "b_idx",
                "b",
                Some("hnsw"),
                vix(Some("hnsw"), Some("hamming"), &[]),
            ),
        ],
    );
    let c = convert(&[t], "postgres", "lancedb", &Options::default()).unwrap();
    assert!(has(&c, IssueCode::IndexDropped, Some("a_idx"), "«l1»"));
    assert!(has(&c, IssueCode::IndexDropped, Some("b_idx"), "Hamming"));
    common::target_ddl("lancedb", &c.tables);
}

/// A LanceDB table as its driver reports it.
fn lance_docs() -> TableSchema {
    table(
        "docs",
        vec![
            not_null(col("id", "BIGINT")),
            col("body", "VARCHAR"),
            col("score", "DOUBLE"),
            col("seen", "TIMESTAMP"),
            col("embedding", "FLOAT[8]"),
            col("half", "FLOAT16[4]"),
            col("wide", "DOUBLE[2]"),
            col("bits", "UTINYINT[16]"),
        ],
        &["id"],
        vec![
            vector_index(
                "embedding_idx",
                "embedding",
                Some("ivf_hnsw_sq"),
                vix(
                    Some("ivf_hnsw_sq"),
                    Some("cosine"),
                    &[("lists", "4"), ("m", "16"), ("ef_construction", "100")],
                ),
            ),
            vector_index(
                "half_idx",
                "half",
                Some("ivf_pq"),
                vix(Some("ivf_pq"), Some("l2"), &[("num_sub_vectors", "2")]),
            ),
            index("id_idx", &["id"], Some("btree"), false),
            index("body_idx", &["body"], Some("fts"), false),
        ],
    )
}

/// LanceDB → LanceDB keeps everything: the same types, the same indexes
/// with their parameters; the driver's DDL takes it.
#[test]
fn lancedb_into_lancedb_keeps_it_all() {
    let c = convert(&[lance_docs()], "lancedb", "lancedb", &Options::default()).unwrap();
    let t = &c.tables[0];
    for (name, expected) in [
        ("embedding", "FLOAT[8]"),
        ("half", "FLOAT16[4]"),
        ("wide", "DOUBLE[2]"),
        ("bits", "UTINYINT[16]"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    assert_eq!(t.indexes.len(), 4);
    assert_eq!(
        index_on(t, "body", false).unwrap().kind.as_deref(),
        Some("fts")
    );
    let ddl = common::target_ddl("lancedb", &c.tables).join("\n");
    assert!(ddl.contains("USING FTS"), "{ddl}");
    assert!(ddl.contains("USING IVF_PQ"), "{ddl}");
}

/// LanceDB → PostgreSQL: the vectors are pgvector's (`vector(n)`,
/// `halfvec(n)`), the IVF_HNSW_SQ index an HNSW one with its `m` and
/// `ef_construction` and the same distance; the key stays.
#[test]
fn lancedb_table_into_postgres() {
    let c = convert(&[lance_docs()], "lancedb", "postgres", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(ty(t, "embedding"), "vector(8)");
    assert_eq!(ty(t, "half"), "halfvec(4)");
    let e = index_on(t, "embedding", true)
        .unwrap()
        .vector
        .as_ref()
        .unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    common::target_ddl("postgres", &c.tables);
}

/// A folder under the temp dir, gone at the end.
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// pgvector's table made by the LanceDB driver from the conversion, read
/// back as LanceDB reports it, and converted to PostgreSQL again: the
/// vectors keep their size and element, the indexes their distances.
#[tokio::test]
async fn round_trip_through_a_lancedb_folder() {
    let dir = Folder(std::env::temp_dir().join(format!(
        "dbine-schema-lancedb-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    let c = convert(&[pg_docs()], "postgres", "lancedb", &Options::default()).unwrap();
    let d = dbine_drivers::find("lancedb").unwrap();
    let cfg = dbine_driver::ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.0.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let mut s = d.connect(&cfg, None).await.unwrap();
    for ddl in common::target_ddl("lancedb", &c.tables) {
        let mut out = QueryOutcome::default();
        s.execute(&ddl, 10, &mut out)
            .await
            .unwrap_or_else(|e| panic!("{ddl}: {e}"));
    }
    let back = s.database_schema().await.unwrap();
    let t = back.iter().find(|t| t.name == "docs").unwrap();
    assert_eq!(ty(t, "embedding"), "FLOAT[768]");
    assert_eq!(ty(t, "thumb"), "FLOAT16[4]");
    assert_eq!(ty(t, "flags"), "UTINYINT[8]");
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    let e = index_on(t, "embedding", true)
        .unwrap()
        .vector
        .as_ref()
        .unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    let pg = convert(&back, "lancedb", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "embedding"), "vector(768)");
    assert_eq!(ty(p, "thumb"), "halfvec(4)");
    let e = index_on(p, "embedding", true)
        .unwrap()
        .vector
        .as_ref()
        .unwrap();
    assert_eq!(e.metric.as_deref(), Some("cosine"));
    common::target_ddl("postgres", &pg.tables);
}
