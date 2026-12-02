//! Conversions into and out of Milvus: a collection is the table and an
//! entity is a row, with one primary key (`Int64` or `VarChar`), typed
//! fields and at least one vector, each with its index.
//!
//! The first half works offline, with tables spelled the way each driver's
//! `database_schema` reports them, and checks that the target driver's own
//! DDL takes what the conversion gives. The second half (`#[ignore]`)
//! creates converted PostgreSQL tables on a real Milvus, loads an entity
//! the way a migration does, reads the collections back and converts them
//! on; it drops its collections first and at the end, also when it fails
//! partway:
//!
//! ```sh
//! DBINE_TEST_MILVUS_URL=http://127.0.0.1:25065 \
//!   cargo test -p dbine-schema --test milvus -- --ignored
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

fn auto(mut c: ColumnDef) -> ColumnDef {
    c.auto_increment = true;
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

fn opts(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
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

fn vector_of<'a>(t: &'a TableSchema, c: &str) -> &'a VectorIndex {
    index_on(t, c, true).vector.as_ref().unwrap()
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

/// The target column a source column's data goes to.
fn target_of<'a>(c: &'a Conversion, source: &str) -> &'a str {
    c.columns
        .iter()
        .find(|m| m.column == source)
        .map(|m| m.target_column.as_str())
        .unwrap_or_else(|| panic!("no mapping of {source}: {:?}", c.columns))
}

/// The body of a Milvus script's request to `endpoint`, for `collection`
/// (its `# …` notes left out).
fn request(script: &str, endpoint: &str, collection: &str) -> Option<Value> {
    let line = format!("POST /v2/vectordb/{endpoint}");
    script.split("\n\n").find_map(|block| {
        let text: Vec<&str> = block.lines().filter(|l| !l.starts_with('#')).collect();
        let (head, body) = text.split_first()?;
        if *head != line {
            return None;
        }
        let v: Value = serde_json::from_str(&body.join("\n")).unwrap();
        (v["collectionName"] == json!(collection)).then_some(v)
    })
}

fn create_body(script: &str, collection: &str) -> Value {
    request(script, "collections/create", collection)
        .unwrap_or_else(|| panic!("no create of {collection}:\n{script}"))
}

/// The field `name` of a create's schema.
fn field(script: &str, collection: &str, name: &str) -> Value {
    create_body(script, collection)["schema"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["fieldName"] == json!(name))
        .cloned()
        .unwrap_or_else(|| panic!("no field {name}:\n{script}"))
}

/// The `indexes/create` entry of field `name`.
fn index_param(script: &str, collection: &str, name: &str) -> Value {
    request(script, "indexes/create", collection)
        .unwrap_or_else(|| panic!("no indexes of {collection}:\n{script}"))["indexParams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["fieldName"] == json!(name))
        .cloned()
        .unwrap_or_else(|| panic!("no index on {name}:\n{script}"))
}

fn index_fields(script: &str, collection: &str) -> Vec<String> {
    request(script, "indexes/create", collection).unwrap()["indexParams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["fieldName"].as_str().unwrap().to_string())
        .collect()
}

/// A pgvector table as the PostgreSQL driver reads it: a dense vector with
/// HNSW, a half-precision one with IVFFlat, a sparse one, and the usual
/// fields of a document table.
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

/// pgvector → Milvus: the key is the primary key, each vector keeps its
/// size, element and index (HNSW with its `M` and `efConstruction`,
/// IVFFlat as IVF_FLAT with its `nlist`), the sparse vector is Milvus's,
/// searched by inner product with SPARSE_INVERTED_INDEX, text lengths are
/// bytes, and the other indexes are scalar ones of one field each. The
/// Milvus driver's script takes it.
#[test]
fn pgvector_table_into_a_milvus_collection() {
    let c = convert(&[pg_docs()], "postgres", "milvus", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!((t.kind.as_str(), t.name.as_str()), ("collection", "docs"));
    assert_eq!(t.schema, None);
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(target_of(&c, "id"), "id");
    for (name, expected) in [
        ("id", "Int64"),
        ("title", "VarChar(800)"),
        ("body", "VarChar(65535)"),
        ("lang", "VarChar(8)"),
        ("price", "Double"),
        ("stock", "Int32"),
        ("ratio", "Double"),
        ("published", "Bool"),
        ("created", "Timestamptz"),
        ("day", "Timestamptz"),
        ("ref", "VarChar(36)"),
        ("tags", "Array(VarChar(65535), 4096)"),
        ("meta", "JSON"),
        ("embedding", "FloatVector(768)"),
        ("thumb", "Float16Vector(4)"),
        ("sp", "SparseFloatVector"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    assert!(!column(t, "id").nullable && !column(t, "id").auto_increment);
    // What changes on the way, said: bytes for characters, decimals as
    // doubles, dates at midnight UTC, text past Milvus's limit, the sparse
    // vector's dimension.
    assert!(has(&c, IssueCode::TypeChanged, Some("title"), "bytes"));
    assert_eq!(
        severity_of(&c, IssueCode::LengthLoss, "body"),
        Some(Severity::Loss)
    );
    assert!(has(&c, IssueCode::TypeChanged, Some("price"), "15 dígitos"));
    assert!(has(&c, IssueCode::TypeChanged, Some("day"), "medianoche"));
    assert!(has(&c, IssueCode::TypeChanged, Some("sp"), "dimensión"));
    // What Milvus refuses in a sparse vector, which pgvector takes.
    assert!(has(&c, IssueCode::TypeChanged, Some("sp"), "negativos"));
    assert_eq!(
        c.issues
            .iter()
            .find(|i| i.object.as_deref() == Some("sp") && i.message.contains("negativos"))
            .map(|i| i.severity),
        Some(Severity::Warning)
    );

    // The vectors' indexes.
    let e = vector_of(t, "embedding");
    assert_eq!(
        (e.algorithm.as_deref(), e.metric.as_deref()),
        (Some("hnsw"), Some("cosine"))
    );
    assert_eq!(e.params.get("m").map(String::as_str), Some("16"));
    assert_eq!(
        e.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    assert!(!c
        .issues
        .iter()
        .any(|i| i.object.as_deref() == Some("docs_embedding_idx")));
    let th = vector_of(t, "thumb");
    assert_eq!(*th, vix(Some("ivf_flat"), Some("l2"), &[("lists", "100")]));
    let s = vector_of(t, "sp");
    assert_eq!(*s, vix(Some("sparse_inverted_index"), Some("ip"), &[]));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_sp_idx"),
        "hnsw"
    ));

    // Scalar indexes: one field each; unique made plain, said; a
    // two-column index one per field; JSON isn't indexed whole.
    let title = index_on(t, "title", false);
    assert!(!title.unique);
    assert_eq!(title.kind, None);
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_title_key"),
        "únicos"
    ));
    assert_eq!(index_on(t, "lang", false).name, "docs_lang_day_idx_lang");
    assert_eq!(index_on(t, "day", false).name, "docs_lang_day_idx_day");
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
        "json_cast_type"
    ));

    // The Milvus driver's script.
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        create_body(&script, "docs")["schema"]["autoID"],
        json!(false)
    );
    assert_eq!(
        field(&script, "docs", "id"),
        json!({"fieldName": "id", "dataType": "Int64", "isPrimary": true})
    );
    assert_eq!(
        field(&script, "docs", "title"),
        json!({"fieldName": "title", "dataType": "VarChar", "elementTypeParams": {"max_length": 800}, "nullable": true})
    );
    assert_eq!(
        field(&script, "docs", "tags"),
        json!({"fieldName": "tags", "dataType": "Array", "elementDataType": "VarChar", "elementTypeParams": {"max_capacity": 4096, "max_length": 65535}, "nullable": true})
    );
    assert_eq!(
        field(&script, "docs", "thumb"),
        json!({"fieldName": "thumb", "dataType": "Float16Vector", "elementTypeParams": {"dim": 4}, "nullable": true})
    );
    assert_eq!(
        index_param(&script, "docs", "embedding"),
        json!({"fieldName": "embedding", "indexName": "docs_embedding_idx", "metricType": "COSINE", "indexType": "HNSW", "params": {"M": 16, "efConstruction": 64}})
    );
    assert_eq!(
        index_param(&script, "docs", "thumb"),
        json!({"fieldName": "thumb", "indexName": "docs_thumb_idx", "metricType": "L2", "indexType": "IVF_FLAT", "params": {"nlist": 100}})
    );
    assert_eq!(
        index_param(&script, "docs", "sp"),
        json!({"fieldName": "sp", "indexName": "docs_sp_idx", "metricType": "IP", "indexType": "SPARSE_INVERTED_INDEX"})
    );
    assert_eq!(
        index_param(&script, "docs", "title"),
        json!({"fieldName": "title", "indexName": "docs_title_key", "indexType": "AUTOINDEX"})
    );
    assert_eq!(
        index_fields(&script, "docs"),
        ["title", "lang", "day", "embedding", "thumb", "sp"]
    );
    // Every vector has its index, so the script says nothing about them.
    assert!(!script.contains("no tiene índice vectorial"), "{script}");
}

/// A collection as the Milvus driver's `table_schema` reads it: every
/// field type, a partition key, a BM25 function and its settings.
fn milvus_probe() -> TableSchema {
    let mut sp_ix = vector_index(
        "sp",
        "sp",
        None,
        vix(
            Some("sparse_inverted_index"),
            Some("bm25"),
            &[("inverted_index_algo", "DAAT_MAXSCORE")],
        ),
    );
    sp_ix.options = opts(&[("mmap.enabled", "false")]);
    TableSchema {
        kind: "collection".into(),
        name: "probe".into(),
        columns: vec![
            not_null(col("id", "Int64")),
            with_options(
                not_null(col("title", "VarChar(200)")),
                &[("enable_analyzer", "true")],
            ),
            with_options(
                not_null(col("cat", "VarChar(64)")),
                &[("partition_key", "true")],
            ),
            col("price", "Float"),
            ColumnDef {
                default_value: Some("7".into()),
                ..not_null(col("n", "Int32"))
            },
            not_null(col("meta", "JSON")),
            not_null(col("tags", "Array(VarChar(32), 8)")),
            col("ts", "Timestamptz"),
            not_null(col("emb", "FloatVector(4)")),
            not_null(col("half", "Float16Vector(3)")),
            not_null(col("bf", "BFloat16Vector(3)")),
            not_null(col("bin", "BinaryVector(16)")),
            not_null(col("sp", "SparseFloatVector")),
            not_null(col("i8", "Int8Vector(4)")),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            index("cat_idx", &["cat"], Some("INVERTED"), false),
            vector_index(
                "emb_idx",
                "emb",
                None,
                vix(
                    Some("hnsw"),
                    Some("cosine"),
                    &[("m", "16"), ("ef_construction", "200")],
                ),
            ),
            vector_index("half", "half", None, vix(Some("flat"), Some("l2"), &[])),
            vector_index(
                "bf",
                "bf",
                None,
                vix(Some("ivf_flat"), Some("ip"), &[("lists", "8")]),
            ),
            vector_index(
                "bin",
                "bin",
                None,
                vix(Some("bin_flat"), Some("hamming"), &[]),
            ),
            sp_ix,
            vector_index(
                "i8",
                "i8",
                None,
                vix(
                    Some("hnsw"),
                    Some("l2"),
                    &[("m", "8"), ("ef_construction", "64")],
                ),
            ),
        ],
        comment: Some("probe".into()),
        options: opts(&[
            ("enableDynamicField", "true"),
            ("shardsNum", "1"),
            ("partitionsNum", "16"),
            ("consistencyLevel", "Bounded"),
            ("collection.ttl.seconds", "0"),
            ("mmap.enabled", "true"),
            (
                "functions",
                r#"[{"name":"bm25","type":"BM25","inputFieldNames":["title"],"outputFieldNames":["sp"]}]"#,
            ),
        ]),
        ..Default::default()
    }
}

/// Milvus → PostgreSQL: the fields' types, each vector with its element
/// and index (BM25 has no counterpart: left out, said), Milvus's settings
/// said. The PostgreSQL driver's DDL takes it. Milvus → Milvus keeps it
/// all, the partition key and the function too.
#[test]
fn milvus_collection_into_postgres_and_within_milvus() {
    let c = convert(&[milvus_probe()], "milvus", "postgres", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "bigint"),
        ("title", "varchar(200)"),
        ("cat", "varchar(64)"),
        ("price", "real"),
        ("n", "integer"),
        ("meta", "jsonb"),
        ("tags", "varchar(32)[]"),
        ("ts", "timestamp(6) with time zone"),
        ("emb", "vector(4)"),
        ("half", "halfvec(3)"),
        ("bin", "bit(16)"),
        ("sp", "sparsevec"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    assert_eq!(column(t, "n").default_value.as_deref(), Some("7"));
    let emb = vector_of(t, "emb");
    assert_eq!(
        (emb.algorithm.as_deref(), emb.metric.as_deref()),
        (Some("hnsw"), Some("cosine"))
    );
    assert_eq!(emb.params.get("m").map(String::as_str), Some("16"));
    assert_eq!(vector_of(t, "bin").metric.as_deref(), Some("hamming"));
    assert_eq!(
        vector_of(t, "bf").algorithm.as_deref(),
        Some("ivfflat"),
        "{:?}",
        t.indexes
    );
    assert!(find_index(t, "sp").is_none());
    assert!(has(&c, IssueCode::IndexDropped, Some("sp"), "bm25"));
    // The partition key and Milvus's settings are said.
    assert!(has(
        &c,
        IssueCode::OptionDropped,
        Some("cat"),
        "partition_key"
    ));
    assert!(has(&c, IssueCode::OptionDropped, Some("partitionsNum"), ""));
    assert!(has(&c, IssueCode::OptionDropped, Some("functions"), ""));
    let script = ddl("postgres", &c.tables);
    assert!(script.contains("USING hnsw"), "{script}");

    // Within Milvus nothing changes.
    let same = convert(&[milvus_probe()], "milvus", "milvus", &Options::default()).unwrap();
    let back = &same.tables[0];
    let src = milvus_probe();
    assert_eq!(back.columns, src.columns);
    assert_eq!(back.indexes, src.indexes);
    assert_eq!(back.primary_key, src.primary_key);
    assert_eq!(back.options, src.options);
    assert_eq!(back.comment, src.comment);
    assert!(same.issues.is_empty(), "{:?}", same.issues);
    let script = ddl("milvus", &same.tables);
    assert_eq!(
        field(&script, "probe", "cat"),
        json!({"fieldName": "cat", "dataType": "VarChar", "elementTypeParams": {"max_length": 64}, "isPartitionKey": true})
    );
    let body = create_body(&script, "probe");
    assert_eq!(body["params"]["partitionsNum"], json!(16));
    assert_eq!(body["schema"]["functions"][0]["type"], json!("BM25"));
    assert_eq!(
        index_param(&script, "probe", "sp"),
        json!({"fieldName": "sp", "indexName": "sp", "metricType": "BM25", "indexType": "SPARSE_INVERTED_INDEX", "params": {"inverted_index_algo": "DAAT_MAXSCORE", "mmap.enabled": false}})
    );
    assert_eq!(
        index_param(&script, "probe", "bin"),
        json!({"fieldName": "bin", "indexName": "bin", "metricType": "HAMMING", "indexType": "BIN_FLAT"})
    );
}

/// The partition key (`partition_key`, Milvus's `isPartitionKey`) and the
/// clustering key stay within Milvus, with the partitions' number; another
/// engine has no such thing, and the report says so per field.
#[test]
fn partition_and_clustering_keys() {
    let t = TableSchema {
        kind: "collection".into(),
        name: "tenants".into(),
        columns: vec![
            not_null(col("id", "VarChar(36)")),
            with_options(
                not_null(col("tenant", "Int64")),
                &[("partition_key", "true")],
            ),
            with_options(not_null(col("ts", "Int64")), &[("clustering_key", "true")]),
            not_null(col("emb", "FloatVector(2)")),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![vector_index(
            "emb",
            "emb",
            None,
            vix(Some("autoindex"), Some("l2"), &[]),
        )],
        options: opts(&[("partitionsNum", "64")]),
        ..Default::default()
    };
    let same = convert(
        std::slice::from_ref(&t),
        "milvus",
        "milvus",
        &Options::default(),
    )
    .unwrap();
    assert_eq!(same.tables[0].columns, t.columns);
    let script = ddl("milvus", &same.tables);
    assert_eq!(
        field(&script, "tenants", "tenant")["isPartitionKey"],
        json!(true)
    );
    assert_eq!(
        field(&script, "tenants", "ts")["isClusteringKey"],
        json!(true)
    );
    assert_eq!(
        create_body(&script, "tenants")["params"]["partitionsNum"],
        json!(64)
    );
    for to in ["postgres", "cassandra", "qdrant"] {
        let c = convert(std::slice::from_ref(&t), "milvus", to, &Options::default()).unwrap();
        assert!(
            has(
                &c,
                IssueCode::OptionDropped,
                Some("tenant"),
                "partition_key"
            ),
            "{to}: {:?}",
            c.issues
        );
        assert!(has(
            &c,
            IssueCode::OptionDropped,
            Some("ts"),
            "clustering_key"
        ));
        ddl(to, &c.tables);
    }
}

/// A collection as the Qdrant driver's `database_schema` reads it.
fn qdrant_docs() -> TableSchema {
    let payload = |field: &str, kind: &str, options: &[(&str, &str)]| IndexDef {
        name: field.into(),
        columns: vec![field.into()],
        kind: Some(kind.into()),
        options: opts(options),
        ..Default::default()
    };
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
            with_options(col("bm25", "sparse_vector"), &[("modifier", "idf")]),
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
                vix(
                    Some("hnsw"),
                    Some("cosine"),
                    &[("m", "32"), ("ef_construction", "100")],
                ),
            ),
            vector_index(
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
            ),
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
        options: opts(&[("shard_number", "2"), ("on_disk_payload", "true")]),
        ..Default::default()
    }
}

/// Qdrant → Milvus: the point id is the key, payload fields take Milvus's
/// types (a name Milvus doesn't take is renamed), each vector its element
/// and index; Manhattan has no counterpart (the vector gets AUTOINDEX with
/// l2, said), a multivector is JSON, a sparse vector Milvus's, indexed by
/// inner product. Milvus → Qdrant: the Qdrant driver takes the result.
#[test]
fn qdrant_and_milvus_both_ways() {
    let c = convert(&[qdrant_docs()], "qdrant", "milvus", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "Int64"),
        ("title", "VarChar(65535)"),
        ("body", "VarChar(65535)"),
        ("created", "Timestamptz"),
        ("payload_text", "VarChar(65535)"),
        ("n", "Int64"),
        ("price", "Double"),
        ("tags", "JSON"),
        ("meta", "JSON"),
        ("text", "FloatVector(4)"),
        ("image", "FloatVector(3)"),
        ("half", "Float16Vector(3)"),
        ("colbert", "JSON"),
        ("bm25", "SparseFloatVector"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    assert_eq!(target_of(&c, "payload.text"), "payload_text");
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("payload.text"),
        "payload_text"
    ));
    assert_eq!(
        severity_of(&c, IssueCode::TypeChanged, "image"),
        Some(Severity::Info)
    );
    let text = vector_of(t, "text");
    assert_eq!(
        *text,
        vix(
            Some("hnsw"),
            Some("cosine"),
            &[("m", "32"), ("ef_construction", "100")]
        )
    );
    // Binary quantization: Milvus has none on HNSW; said.
    let image = vector_of(t, "image");
    assert_eq!(image.algorithm.as_deref(), Some("hnsw"));
    assert!(has(&c, IssueCode::IndexChanged, Some("image"), "binary"));
    // Manhattan: no index, so AUTOINDEX with l2, said.
    assert!(has(&c, IssueCode::IndexDropped, Some("half"), "l1"));
    assert_eq!(
        *vector_of(t, "half"),
        vix(Some("autoindex"), Some("l2"), &[])
    );
    assert!(has(&c, IssueCode::IndexChanged, Some("half"), "l2"));
    // A multivector is JSON here: its index is left out.
    assert!(t.indexes.iter().all(|i| i.columns != ["colbert"]));
    assert!(has(&c, IssueCode::IndexDropped, Some("colbert"), "vector"));
    // The sparse vector had no index in Qdrant: inner product.
    assert_eq!(
        *vector_of(t, "bm25"),
        vix(Some("autoindex"), Some("ip"), &[])
    );
    // Payload indexes are scalar ones; Qdrant's own settings are said.
    assert_eq!(index_on(t, "payload_text", false).kind, None);
    assert!(has(&c, IssueCode::OptionDropped, Some("body"), "tokenizer"));
    assert!(has(&c, IssueCode::OptionDropped, Some("shard_number"), ""));
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        index_param(&script, "docs", "half"),
        json!({"fieldName": "half", "indexName": "half", "metricType": "L2", "indexType": "AUTOINDEX"})
    );
    assert_eq!(
        index_param(&script, "docs", "bm25"),
        json!({"fieldName": "bm25", "indexName": "bm25", "metricType": "IP", "indexType": "AUTOINDEX"})
    );

    // Milvus → Qdrant.
    let q = convert(&[milvus_probe()], "milvus", "qdrant", &Options::default()).unwrap();
    let t = &q.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    for (name, expected) in [
        ("id", "integer"),
        ("title", "keyword"),
        ("emb", "vector(4)"),
        ("half", "vector(3, float16)"),
        ("bf", "vector(3)"),
        ("i8", "vector(4)"),
        ("bin", "vector(16)"),
        ("sp", "sparse_vector"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    ddl("qdrant", &q.tables);
}

/// The primary key: one integer column is an Int64 key, one text column a
/// VarChar key (its length in bytes); an auto-increment key is autoID and
/// takes given keys too. Any other key, or none, gets a new autoID key
/// (`id`, or `pk` when `id` is taken), its columns staying as indexed
/// fields; a table without a vector gets one.
#[test]
fn primary_keys_from_the_source() {
    // An auto-increment integer key.
    let t = table(
        "notes",
        vec![
            auto(not_null(col("id", "integer"))),
            col("emb", "vector(3)"),
            auto(not_null(col("seq", "bigint"))),
        ],
        &["id"],
        vec![],
    );
    let c = convert(&[t], "postgres", "milvus", &Options::default()).unwrap();
    let n = &c.tables[0];
    assert_eq!(ty(n, "id"), "Int64");
    assert!(column(n, "id").auto_increment);
    assert!(has(&c, IssueCode::TypeChanged, Some("id"), "Int64"));
    assert!(has(
        &c,
        IssueCode::AutoIncrementChanged,
        Some("id"),
        "allow_insert_auto_id"
    ));
    let props: Value = serde_json::from_str(&n.options["properties"]).unwrap();
    assert_eq!(props, json!({"allow_insert_auto_id": "true"}));
    // Milvus makes only the key.
    assert!(!column(n, "seq").auto_increment);
    assert!(has(
        &c,
        IssueCode::AutoIncrementDropped,
        Some("seq"),
        "autoID"
    ));
    // A vector without an index: AUTOINDEX with l2, said.
    assert_eq!(
        *vector_of(n, "emb"),
        vix(Some("autoindex"), Some("l2"), &[])
    );
    assert!(has(&c, IssueCode::IndexChanged, Some("emb"), "l2"));
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        create_body(&script, "notes")["schema"]["autoID"],
        json!(true)
    );
    assert_eq!(
        request(&script, "collections/alter_properties", "notes").unwrap()["properties"],
        json!({"allow_insert_auto_id": "true"})
    );
    assert!(!script.contains("sin valor automático"), "{script}");

    // Text and UUID keys.
    for (src, expected) in [
        ("character varying(3)", "VarChar(12)"),
        ("uuid", "VarChar(36)"),
        ("text", "VarChar(65535)"),
    ] {
        let t = table(
            "paises",
            vec![not_null(col("codigo", src)), col("emb", "vector(2)")],
            &["codigo"],
            vec![],
        );
        let c = convert(&[t], "postgres", "milvus", &Options::default()).unwrap();
        let p = &c.tables[0];
        assert_eq!(p.primary_key.as_ref().unwrap().columns, ["codigo"]);
        assert_eq!(ty(p, "codigo"), expected, "{src}");
        let script = ddl("milvus", &c.tables);
        assert_eq!(field(&script, "paises", "codigo")["isPrimary"], json!(true));
    }

    // A composite key: its columns stay, indexed; a new key `pk`, since
    // `id` is taken; and a vector, since the table has none.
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
    let c = convert(&[t], "postgres", "milvus", &Options::default()).unwrap();
    let v = &c.tables[0];
    assert_eq!(v.columns[0].name, "pk");
    assert_eq!(ty(v, "pk"), "Int64");
    assert!(column(v, "pk").auto_increment && !column(v, "pk").nullable);
    assert_eq!(v.primary_key.as_ref().unwrap().columns, ["pk"]);
    assert_eq!(target_of(&c, "id"), "id");
    assert_eq!(ty(v, "id"), "Int32");
    // The new key has no source: Milvus makes it.
    assert!(c
        .columns
        .iter()
        .any(|m| m.column.is_empty() && m.target_column == "pk"));
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "id, linea"));
    // Whole sentences, each translated as is.
    assert!(has(
        &c,
        IssueCode::PrimaryKeyDropped,
        None,
        "quedan como campos comunes, con un índice por campo. Se agrega «pk»"
    ));
    assert_eq!(
        c.issues
            .iter()
            .find(|i| i.code == IssueCode::PrimaryKeyDropped)
            .map(|i| i.severity),
        Some(Severity::Warning)
    );
    assert_eq!(index_on(v, "id", false).kind, None);
    assert_eq!(index_on(v, "linea", false).kind, None);
    let vector = column(v, "vector");
    assert_eq!(
        (vector.data_type.as_str(), vector.nullable),
        ("FloatVector(768)", true)
    );
    assert_eq!(
        *vector_of(v, "vector"),
        vix(Some("autoindex"), Some("l2"), &[])
    );
    assert!(has(&c, IssueCode::TableChanged, None, "FloatVector(768)"));
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        field(&script, "ventas", "pk"),
        json!({"fieldName": "pk", "dataType": "Int64", "isPrimary": true})
    );
    assert_eq!(
        create_body(&script, "ventas")["schema"]["autoID"],
        json!(true)
    );
    assert_eq!(index_fields(&script, "ventas"), ["id", "linea", "vector"]);
    assert!(request(&script, "collections/alter_properties", "ventas").is_none());

    // No key at all, and a key Milvus can't have.
    let t = table(
        "log",
        vec![col("linea", "text"), col("emb", "vector(3)")],
        &[],
        vec![],
    );
    let c = convert(&[t], "postgres", "milvus", &Options::default()).unwrap();
    assert_eq!(c.tables[0].columns[0].name, "id");
    assert!(has(&c, IssueCode::PrimaryKeyAdded, None, "autoID"));
    ddl("milvus", &c.tables);
    let t = table(
        "medidas",
        vec![
            not_null(col("valor", "double precision")),
            col("emb", "vector(3)"),
        ],
        &["valor"],
        vec![],
    );
    let c = convert(&[t], "postgres", "milvus", &Options::default()).unwrap();
    assert_eq!(c.tables[0].primary_key.as_ref().unwrap().columns, ["id"]);
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "valor"));
    assert_eq!(index_on(&c.tables[0], "valor", false).kind, None);
    ddl("milvus", &c.tables);
}

/// Other engines' vectors: an element Milvus lacks is float32 (a loss only
/// for float64), int8 vectors are Int8Vector with HNSW, bits are binary
/// vectors searched by hamming or jaccard (as 0 and 1 floats when they
/// aren't a multiple of 8), 8-bit quantization is HNSW_SQ, and a vector
/// without a dimension is JSON.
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
        indexes: vec![
            vector_index(
                "EMB_V64",
                "V64",
                Some("VECTOR"),
                vix(Some("hnsw"), Some("l2"), &[]),
            ),
            vector_index(
                "EMB_V8",
                "V8",
                Some("VECTOR"),
                vix(Some("ivf"), Some("cosine"), &[]),
            ),
        ],
        ..Default::default()
    };
    let c = convert(&[ora], "oracle", "milvus", &Options::default()).unwrap();
    let t = &c.tables[0];
    // Oracle's upper-case names folded, as in the other JSON engines.
    assert_eq!(t.name, "emb");
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(ty(t, "id"), "Int64");
    assert_eq!(ty(t, "v64"), "FloatVector(3)");
    assert_eq!(
        severity_of(&c, IssueCode::PrecisionLoss, "V64"),
        Some(Severity::Loss)
    );
    assert_eq!(ty(t, "v8"), "Int8Vector(3)");
    assert_eq!(*vector_of(t, "v8"), vix(Some("hnsw"), Some("cosine"), &[]));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("EMB_V8"),
        "Int8Vector"
    ));
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        index_param(&script, "emb", "v8"),
        json!({"fieldName": "v8", "indexName": "emb_v8", "metricType": "COSINE", "indexType": "HNSW"})
    );

    // pgvector bits.
    let bits = table(
        "fp",
        vec![
            not_null(col("id", "integer")),
            col("a", "bit(16)"),
            col("b", "bit(16)"),
            col("c", "bit(12)"),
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
                Some("ivfflat"),
                vix(Some("ivfflat"), Some("jaccard"), &[("lists", "4")]),
            ),
            vector_index(
                "fp_c",
                "c",
                Some("hnsw"),
                vix(Some("hnsw"), Some("hamming"), &[]),
            ),
        ],
    );
    let c = convert(&[bits], "postgres", "milvus", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(ty(t, "a"), "BinaryVector(16)");
    // Milvus builds HNSW on bits too: it stays.
    assert_eq!(*vector_of(t, "a"), vix(Some("hnsw"), Some("hamming"), &[]));
    assert!(!has(&c, IssueCode::IndexChanged, Some("fp_a"), "hnsw"));
    assert_eq!(
        *vector_of(t, "b"),
        vix(Some("bin_ivf_flat"), Some("jaccard"), &[("lists", "4")])
    );
    assert_eq!(ty(t, "c"), "FloatVector(12)");
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("c"),
        "múltiplo de 8"
    ));
    assert_eq!(*vector_of(t, "c"), vix(Some("hnsw"), Some("l2"), &[]));
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        index_param(&script, "fp", "a"),
        json!({"fieldName": "a", "indexName": "fp_a", "metricType": "HAMMING", "indexType": "HNSW"})
    );
    assert_eq!(
        index_param(&script, "fp", "b"),
        json!({"fieldName": "b", "indexName": "fp_b", "metricType": "JACCARD", "indexType": "BIN_IVF_FLAT", "params": {"nlist": 4}})
    );

    // Elasticsearch: a flat index stays exact; 8-bit quantization is
    // HNSW_SQ; byte vectors are Int8Vector. No key: a new one.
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
                vix(Some("hnsw"), Some("ip"), &[("quantization", "int8")]),
            ),
            vector_index("byte", "byte", None, vix(Some("hnsw"), Some("l2"), &[])),
        ],
        ..Default::default()
    };
    let c = convert(&[es], "elasticsearch", "milvus", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
    assert_eq!(vector_of(t, "emb").algorithm.as_deref(), Some("flat"));
    assert_eq!(*vector_of(t, "q"), vix(Some("hnsw_sq"), Some("ip"), &[]));
    assert_eq!(ty(t, "byte"), "Int8Vector(4)");
    let script = ddl("milvus", &c.tables);
    assert_eq!(
        index_param(&script, "docs", "emb")["indexType"],
        json!("FLAT")
    );
    assert_eq!(
        index_param(&script, "docs", "q")["indexType"],
        json!("HNSW_SQ")
    );

    // No dimension: JSON, without its index; and so no vector at all.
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
    let c = convert(&[mongo], "mongodb", "milvus", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["_id"]);
    assert_eq!(ty(t, "_id"), "VarChar(96)");
    assert_eq!(ty(t, "emb"), "JSON");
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
    assert_eq!(ty(t, "vector"), "FloatVector(768)");
    ddl("milvus", &c.tables);
}

/// Names Milvus takes (letters, digits and `_`, not starting with a digit),
/// defaults it can hold, and comments: the collection keeps its
/// description, a field doesn't (the REST API takes none).
#[test]
fn names_defaults_and_comments() {
    let mut t = table(
        "Ventas 2024",
        vec![
            ColumnDef {
                comment: Some("la clave".into()),
                ..not_null(col("id", "bigint"))
            },
            col("año", "integer"),
            col("1er_pago", "date"),
            ColumnDef {
                default_value: Some("'nuevo'::character varying".into()),
                ..col("estado", "character varying(10)")
            },
            ColumnDef {
                default_value: Some("7".into()),
                ..col("cuotas", "integer")
            },
            ColumnDef {
                default_value: Some("now()".into()),
                ..col("creado", "timestamp with time zone")
            },
            col("emb", "vector(2)"),
        ],
        &["id"],
        vec![index("por año", &["año"], None, false)],
    );
    t.comment = Some("ventas del año".into());
    let c = convert(&[t], "postgres", "milvus", &Options::default()).unwrap();
    let v = &c.tables[0];
    assert_eq!(v.name, "Ventas_2024");
    assert!(has(&c, IssueCode::IdentifierRenamed, None, "Ventas_2024"));
    assert_eq!(target_of(&c, "año"), "a_o");
    assert_eq!(target_of(&c, "1er_pago"), "_1er_pago");
    assert!(has(&c, IssueCode::IdentifierRenamed, Some("año"), "a_o"));
    assert_eq!(index_on(v, "a_o", false).name, "por_a_o");
    assert_eq!(
        column(v, "estado").default_value.as_deref(),
        Some("'nuevo'")
    );
    assert_eq!(column(v, "cuotas").default_value.as_deref(), Some("7"));
    assert_eq!(column(v, "creado").default_value, None);
    assert!(has(&c, IssueCode::DefaultDropped, Some("creado"), "now()"));
    assert_eq!(v.comment.as_deref(), Some("ventas del año"));
    assert_eq!(column(v, "id").comment, None);
    assert!(has(
        &c,
        IssueCode::CommentDropped,
        Some("id"),
        "descripción"
    ));
    let script = ddl("milvus", &c.tables);
    let body = create_body(&script, "Ventas_2024");
    assert_eq!(body["description"], json!("ventas del año"));
    assert_eq!(
        field(&script, "Ventas_2024", "estado")["defaultValue"],
        json!("nuevo")
    );
    assert_eq!(
        field(&script, "Ventas_2024", "cuotas")["defaultValue"],
        json!(7)
    );
    assert!(!script.contains("descripción de un campo"), "{script}");
}

// ---- against a real Milvus -------------------------------------------------

type S = Box<dyn Session>;

const DOCS: &str = "dbine_it_schema_docs";
const LINES: &str = "dbine_it_schema_lines";

async fn milvus() -> Option<S> {
    let Ok(url) = std::env::var("DBINE_TEST_MILVUS_URL") else {
        eprintln!("DBINE_TEST_MILVUS_URL no está definida: se saltea");
        return None;
    };
    let cfg = ConnectionConfig {
        driver: "milvus".into(),
        host: url,
        ..Default::default()
    };
    let d = dbine_drivers::find("milvus").unwrap();
    Some(d.connect(&cfg, None).await.expect("milvus"))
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

fn post(endpoint: &str, body: Value) -> String {
    format!("POST /v2/vectordb/{endpoint}\n{body}")
}

/// The entities of `collection` that `filter` finds (their `fields`), once
/// Milvus shows them: an insert becomes visible within a moment.
async fn entities(s: &mut S, collection: &str, filter: &str, fields: &[&str]) -> Vec<Value> {
    for _ in 0..40 {
        let out = run(
            s,
            &post(
                "entities/query",
                json!({"collectionName": collection, "filter": filter, "outputFields": fields, "limit": 10}),
            ),
        )
        .await;
        let r = &out.results[0];
        if !r.rows.is_empty() {
            return r
                .rows
                .iter()
                .map(|row| {
                    Value::Object(
                        r.columns
                            .iter()
                            .zip(row)
                            .map(|(c, v)| (c.name.clone(), v.clone()))
                            .collect(),
                    )
                })
                .collect();
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    panic!("no entity of {collection} matches {filter}");
}

async fn cleanup() {
    if let Some(mut s) = milvus().await {
        let drops: Vec<String> = [DOCS, LINES]
            .iter()
            .map(|c| post("collections/drop", json!({"collectionName": c})))
            .collect();
        let drops: Vec<&str> = drops.iter().map(String::as_str).collect();
        common::exec_quiet(&mut s, &drops).await;
    }
}

async fn scenario() {
    let mut s = milvus().await.unwrap();
    // pgvector's documents, with a bigserial key; and order lines, with a
    // composite key and no vector.
    let mut docs = pg_docs();
    docs.name = DOCS.into();
    docs.columns[0].auto_increment = true;
    let lines = table(
        LINES,
        vec![
            not_null(col("id", "integer")),
            not_null(col("linea", "smallint")),
            col("monto", "numeric(12,2)"),
            col("nota", "text"),
        ],
        &["id", "linea"],
        vec![],
    );
    let c = convert(&[docs, lines], "postgres", "milvus", &Options::default()).unwrap();
    for script in common::target_ddl("milvus", &c.tables) {
        run(&mut s, &script).await;
    }

    // An entity as a migration loads it: its key (the collection is
    // autoID, and takes given keys too), the fields as the source driver
    // reads them (timestamps as text with their zone, dates as text), the
    // vectors as JSON.
    let embedding: Vec<f32> = (0..768).map(|i| (i % 7) as f32 / 7.0).collect();
    run(
        &mut s,
        &post(
            "entities/insert",
            json!({"collectionName": DOCS, "data": [{
                "id": 41, "title": "ñandú ".repeat(100).trim_end(), "body": "uno", "lang": "es",
                "price": 12.5, "stock": 3, "ratio": 0.5, "published": true,
                "created": "2024-01-31 13:45:00.123456+00:00", "day": "2024-01-31T00:00:00Z",
                "ref": "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11", "tags": ["a", "b"],
                "meta": {"k": 1}, "embedding": embedding, "thumb": [0.5, 0.25, 0.0, 1.0],
                "sp": {"3": 0.5, "7": 0.25}
            }]}),
        ),
    )
    .await;
    // The scalar indexes take those values: a filter on them finds it,
    // with the key it was given.
    let found = entities(
        &mut s,
        DOCS,
        r#"lang == "es" and day == ISO "2024-01-31T00:00:00Z" and created == ISO "2024-01-31T13:45:00.123456Z""#,
        &["id", "created"],
    )
    .await;
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0]["id"], json!(41), "{found:?}");
    // A line, as a migration loads it: no key (Milvus makes it) and no
    // vector (the one the collection got is left empty).
    run(
        &mut s,
        &post(
            "entities/insert",
            json!({"collectionName": LINES, "data": [{"id": 7, "linea": 2, "monto": 10.5, "nota": "x"}]}),
        ),
    )
    .await;
    let line = entities(&mut s, LINES, "id == 7 and linea == 2", &["pk", "vector"]).await;
    // Big keys reach the grid as text.
    let key = match &line[0]["pk"] {
        Value::String(s) => s.parse::<i64>().ok(),
        k => k.as_i64(),
    };
    assert!(key.is_some_and(|k| k > 0), "{line:?}");
    assert_eq!(line[0]["vector"], Value::Null, "{line:?}");

    // Read back: what the conversion made, as Milvus reports it.
    let back = common::read(&mut s, &[DOCS, LINES]).await;
    assert_eq!(back.len(), 2, "both collections are read back");
    let t = &back[0];
    for (name, expected) in [
        ("id", "Int64"),
        ("title", "VarChar(800)"),
        ("created", "Timestamptz"),
        ("tags", "Array(VarChar(65535), 4096)"),
        ("embedding", "FloatVector(768)"),
        ("thumb", "Float16Vector(4)"),
        ("sp", "SparseFloatVector"),
    ] {
        assert_eq!(common::col(t, name).data_type, expected, "{name}");
    }
    assert!(common::col(t, "id").auto_increment);
    let props: Value = serde_json::from_str(&t.options["properties"]).unwrap();
    assert_eq!(props["allow_insert_auto_id"], json!("true"));
    let e = vector_of(t, "embedding");
    assert_eq!(
        (e.algorithm.as_deref(), e.metric.as_deref()),
        (Some("hnsw"), Some("cosine"))
    );
    assert_eq!(
        e.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    assert_eq!(
        *vector_of(t, "thumb"),
        vix(Some("ivf_flat"), Some("l2"), &[("lists", "100")])
    );
    assert_eq!(vector_of(t, "sp").metric.as_deref(), Some("ip"));
    for f in ["title", "lang", "day"] {
        assert!(index_on(t, f, false).vector.is_none(), "{f}");
    }
    let l = &back[1];
    assert_eq!(l.primary_key.as_ref().unwrap().columns, ["pk"]);
    assert!(common::col(l, "pk").auto_increment);
    assert_eq!(common::col(l, "vector").data_type, "FloatVector(768)");
    assert!(common::col(l, "vector").nullable);
    for f in ["id", "linea"] {
        assert!(index_on(l, f, false).vector.is_none(), "{f}");
    }

    // Within Milvus, the DDL takes what it read; on to PostgreSQL, the
    // vectors and the fields' types.
    let same = convert(&back, "milvus", "milvus", &Options::default()).unwrap();
    ddl("milvus", &same.tables);
    let pg = convert(&back, "milvus", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "embedding"), "vector(768)");
    assert_eq!(ty(p, "thumb"), "halfvec(4)");
    assert_eq!(ty(p, "sp"), "sparsevec");
    assert_eq!(ty(p, "created"), "timestamp(6) with time zone");
    assert_eq!(ty(p, "title"), "varchar(800)");
    ddl("postgres", &pg.tables);
}

#[tokio::test]
#[ignore]
async fn live_pgvector_into_milvus_and_back() {
    if std::env::var("DBINE_TEST_MILVUS_URL").is_err() {
        eprintln!("DBINE_TEST_MILVUS_URL not set; skipping");
        return;
    }
    cleanup().await;
    let outcome = tokio::spawn(scenario()).await;
    cleanup().await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
