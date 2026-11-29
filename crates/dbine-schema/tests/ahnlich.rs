//! Conversions into and out of Ahnlich: a store is the table and an entry is
//! a row, with `key` (the vector every entry is keyed by, its only identity)
//! and the value's fields (text, or bytes for `image` and `audio`).
//!
//! The first half works offline, with tables spelled the way each driver's
//! `database_schema` reports them, and checks that the target driver's own
//! DDL takes what the conversion gives. The second half (`#[ignore]`)
//! creates a converted pgvector table on a real `ahnlich-db`, writes an
//! entry the way a migration does, reads the store back and converts it to
//! PostgreSQL; it drops its store first and at the end, also when it fails
//! partway:
//!
//! ```sh
//! DBINE_TEST_AHNLICH_URL=127.0.0.1:25080 \
//!   cargo test -p dbine-schema --test ahnlich -- --ignored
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

/// The index on column `c` alone (a vector index when `vector`).
fn index_on<'a>(t: &'a TableSchema, c: &str, vector: bool) -> Option<&'a IndexDef> {
    t.indexes
        .iter()
        .find(|i| i.columns == [c] && i.vector.is_some() == vector)
}

/// The vector index of `algorithm`.
fn algorithm_index<'a>(t: &'a TableSchema, algorithm: &str) -> &'a VectorIndex {
    t.indexes
        .iter()
        .filter_map(|i| i.vector.as_ref())
        .find(|v| v.algorithm.as_deref() == Some(algorithm))
        .unwrap_or_else(|| panic!("no {algorithm} index in {}: {:?}", t.name, t.indexes))
}

/// An issue with `code` about `object` whose message says `says`.
fn has(c: &Conversion, code: IssueCode, object: Option<&str>, says: &str) -> bool {
    c.issues.iter().any(|i| {
        i.code == code
            && (object.is_none() || i.object.as_deref() == object)
            && i.message.contains(says)
    })
}

fn severity_of(c: &Conversion, code: IssueCode, object: Option<&str>) -> Option<Severity> {
    c.issues
        .iter()
        .find(|i| i.code == code && i.object.as_deref() == object)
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

/// The `CREATESTORE` line of a script (its comments left out).
fn create_line(script: &str) -> &str {
    script
        .lines()
        .find(|l| l.starts_with("CREATESTORE"))
        .unwrap_or_else(|| panic!("no CREATESTORE in {script}"))
}

/// A pgvector table as the PostgreSQL driver reads it: a dense vector with
/// HNSW, a half-precision one with IVFFlat, a sparse one, a field named
/// like the driver's `key` column, and the usual fields of a document
/// table.
fn pg_docs() -> TableSchema {
    table(
        "docs",
        vec![
            not_null(col("id", "bigint")),
            col("title", "character varying(200)"),
            col("lang", "character(2)"),
            col("price", "numeric(10,2)"),
            col("published", "boolean"),
            col("day", "date"),
            col("meta", "jsonb"),
            col("photo", "bytea"),
            col("key", "text"),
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
        ],
    )
}

/// pgvector → Ahnlich: the indexed vector is the key (renamed `key`, the
/// field `key` moves aside), its HNSW keeps its distance and parameters,
/// the other vectors are text fields without their indexes, the source's
/// key is a field with a predicate index, every other value is text, and
/// the driver's script takes it.
#[test]
fn pgvector_table_into_an_ahnlich_store() {
    let c = convert(&[pg_docs()], "postgres", "ahnlich", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!((t.kind.as_str(), t.name.as_str()), ("collection", "docs"));
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["key"]);
    assert_eq!(target_of(&c, "embedding"), "key");
    assert_eq!(ty(t, "key"), "vector(768)");
    assert!(!column(t, "key").nullable);
    assert!(has(
        &c,
        IssueCode::IdentifierRenamed,
        Some("embedding"),
        "«key»"
    ));
    // A field named `key` is shown as `metadata.key`, the driver's name.
    assert_eq!(target_of(&c, "key"), "metadata.key");
    assert_eq!(ty(t, "metadata.key"), "string");
    for (name, expected) in [
        ("id", "string"),
        ("title", "string"),
        ("lang", "string"),
        ("price", "string"),
        ("published", "string"),
        ("day", "string"),
        ("meta", "string"),
        ("photo", "image"),
        ("thumb", "string"),
        ("sp", "string"),
    ] {
        assert_eq!(ty(t, name), expected, "{name}");
    }
    // Numbers, dates and JSON as text, said; a second vector a text field.
    assert!(has(&c, IssueCode::TypeChanged, Some("price"), "texto"));
    assert!(has(&c, IssueCode::TypeChanged, Some("day"), "texto"));
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("thumb"),
        "un solo vector"
    ));
    assert!(has(
        &c,
        IssueCode::TypeApproximated,
        Some("sp"),
        "dispersos"
    ));

    // The source's key: a field, findable by a predicate index, said; the
    // same vector twice is one entry.
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "(id)"));
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "mismo vector"));
    assert_eq!(
        severity_of(&c, IssueCode::PrimaryKeyDropped, None),
        Some(Severity::Warning)
    );
    assert!(index_on(t, "id", false).is_some(), "{:?}", t.indexes);

    // The key's HNSW, as it was; the other vectors' indexes left out.
    let h = algorithm_index(t, "hnsw");
    assert_eq!(h.metric.as_deref(), Some("cosine"));
    assert_eq!(h.params.get("m").map(String::as_str), Some("16"));
    assert_eq!(
        h.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    assert!(t.indexes.iter().filter(|i| i.vector.is_some()).count() == 1);
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_thumb_idx"),
        "clave"
    ));
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("docs_sp_idx"),
        "dispersos"
    ));
    // Predicate indexes: one field each, unique made plain.
    let title = index_on(t, "title", false).unwrap();
    assert!(!title.unique);
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_title_key"),
        "únicos"
    ));
    assert!(index_on(t, "lang", false).is_some());
    assert!(index_on(t, "day", false).is_some());
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("docs_lang_day_idx"),
        "lang, day"
    ));

    // The Ahnlich driver's script (16 connections is its default).
    let script = ddl("ahnlich", &c.tables);
    assert_eq!(
        create_line(&script),
        "CREATESTORE docs DIMENSION 768 PREDICATES (title, lang, day, id) NONLINEARALGORITHMINDEX (hnsw {distance: cosine, ef_construction: 64})",
        "{script}"
    );
}

/// A store as the Ahnlich driver's `database_schema` reads it.
fn ahnlich_docs() -> TableSchema {
    TableSchema {
        kind: "collection".into(),
        schema: Some("public".into()),
        name: "docs".into(),
        columns: vec![
            not_null(col("key", "vector(3)")),
            col("lang", "string"),
            col("title", "string"),
            col("img", "image"),
            col("metadata.key", "string"),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["key".into()],
        }),
        indexes: vec![
            vector_index("kdtree", "key", None, vix(Some("kdtree"), Some("l2"), &[])),
            vector_index(
                "hnsw",
                "key",
                None,
                vix(
                    Some("hnsw"),
                    Some("cosine"),
                    &[("m", "24"), ("ef_construction", "100")],
                ),
            ),
            index("lang", &["lang"], None, false),
        ],
        ..Default::default()
    }
}

/// Ahnlich → PostgreSQL: the key is a `vector(3)` key, the fields text and
/// bytes, the HNSW an HNSW; and back into Ahnlich, the same store.
#[test]
fn ahnlich_store_into_postgres_and_back() {
    let c = convert(
        &[ahnlich_docs()],
        "ahnlich",
        "postgres",
        &Options::default(),
    )
    .unwrap();
    let p = &c.tables[0];
    assert_eq!(ty(p, "key"), "vector(3)");
    assert_eq!(ty(p, "title"), "text");
    assert_eq!(ty(p, "img"), "bytea");
    assert_eq!(p.primary_key.as_ref().unwrap().columns, ["key"]);
    let metrics: Vec<Option<&str>> = p
        .indexes
        .iter()
        .filter_map(|i| i.vector.as_ref())
        .map(|v| v.metric.as_deref())
        .collect();
    assert!(metrics.contains(&Some("cosine")), "{:?}", p.indexes);
    ddl("postgres", &c.tables);

    // Ahnlich to Ahnlich: same family, kept as it is.
    let same = convert(&[ahnlich_docs()], "ahnlich", "ahnlich", &Options::default()).unwrap();
    let s = &same.tables[0];
    assert_eq!(ty(s, "key"), "vector(3)");
    assert_eq!(ty(s, "metadata.key"), "string");
    let script = ddl("ahnlich", &same.tables);
    assert_eq!(
        create_line(&script),
        "CREATESTORE docs DIMENSION 3 PREDICATES (lang) NONLINEARALGORITHMINDEX (kdtree, hnsw {distance: cosine, maximum_connections: 24})",
        "{script}"
    );
}

/// What isn't one vector keying each row: no vector at all can't be a
/// store; a key that is the vector needs no note; with two vectors the
/// indexed one is the key; a vector without an index gets none (each
/// search names its algorithm), said; an index without a distance gets l2.
#[test]
fn the_vector_that_keys_each_entry() {
    // No vector: the store can't exist, said; the driver refuses it.
    let t = table(
        "log",
        vec![not_null(col("id", "integer")), col("line", "text")],
        &["id"],
        vec![],
    );
    let c = convert(&[t], "postgres", "ahnlich", &Options::default()).unwrap();
    assert!(has(&c, IssueCode::TableChanged, None, "no tiene ninguno"));
    assert_eq!(
        severity_of(&c, IssueCode::TableChanged, None),
        Some(Severity::Dropped)
    );
    let d = dbine_drivers::find("ahnlich").unwrap();
    let e = d
        .table_ddl(
            &c.tables[0],
            dbine_driver::DdlParts {
                create: true,
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(e.to_string().contains("vector"), "{e}");

    // The vector is the source's key: nothing to say about the key.
    let t = table(
        "faces",
        vec![not_null(col("emb", "vector(4)")), col("who", "text")],
        &["emb"],
        vec![],
    );
    let c = convert(&[t], "postgres", "ahnlich", &Options::default()).unwrap();
    let f = &c.tables[0];
    assert_eq!(target_of(&c, "emb"), "key");
    assert_eq!(f.primary_key.as_ref().unwrap().columns, ["key"]);
    assert!(!c.issues.iter().any(|i| matches!(
        i.code,
        IssueCode::PrimaryKeyDropped | IssueCode::PrimaryKeyAdded
    )));
    // The key is never null: no note that the target takes nulls there.
    assert!(
        !c.issues
            .iter()
            .any(|i| i.code == IssueCode::NullabilityChanged && i.object.as_deref() == Some("emb")),
        "{:?}",
        c.issues
    );
    // Without an index: none made; each search names its algorithm, and
    // the values stay as they come.
    assert!(f.indexes.iter().all(|i| i.vector.is_none()));
    assert!(has(
        &c,
        IssueCode::IndexChanged,
        Some("key"),
        "euclideandistance"
    ));
    assert_eq!(
        create_line(&ddl("ahnlich", &c.tables)),
        "CREATESTORE faces DIMENSION 4"
    );

    // Two vectors, no key: the indexed one keys the store; same vector, one entry.
    let t = table(
        "pairs",
        vec![
            col("a", "vector(2)"),
            col("b", "vector(3)"),
            col("similarity", "real"),
        ],
        &[],
        vec![vector_index(
            "pairs_b",
            "b",
            Some("hnsw"),
            vix(Some("hnsw"), None, &[]),
        )],
    );
    let c = convert(&[t], "postgres", "ahnlich", &Options::default()).unwrap();
    let p = &c.tables[0];
    assert_eq!(target_of(&c, "b"), "key");
    assert_eq!(ty(p, "key"), "vector(3)");
    assert_eq!(ty(p, "a"), "string");
    assert_eq!(target_of(&c, "similarity"), "metadata.similarity");
    assert!(has(&c, IssueCode::PrimaryKeyAdded, None, "mismo vector"));
    // A key vector that may be null in the source: a row without one can't be an entry.
    assert!(has(
        &c,
        IssueCode::NullabilityChanged,
        Some("b"),
        "sin vector"
    ));
    assert_eq!(
        severity_of(&c, IssueCode::NullabilityChanged, Some("b")),
        Some(Severity::Warning)
    );
    // An index without a distance: l2, Ahnlich's HNSW default.
    assert_eq!(algorithm_index(p, "hnsw").metric.as_deref(), Some("l2"));
    assert!(has(&c, IssueCode::IndexChanged, Some("pairs_b"), "l2"));
    assert_eq!(
        create_line(&ddl("ahnlich", &c.tables)),
        "CREATESTORE pairs DIMENSION 3 NONLINEARALGORITHMINDEX (hnsw)"
    );
}

/// Other engines' vectors: float64 loses precision as float32, a flat
/// index needs none, a metric Ahnlich lacks drops the index.
#[test]
fn vectors_from_other_engines() {
    let ora = TableSchema {
        name: "EMB".into(),
        columns: vec![
            not_null(col("ID", "NUMBER(10)")),
            col("V64", "VECTOR(3, FLOAT64)"),
        ],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["ID".into()],
        }),
        indexes: vec![vector_index(
            "EMB_V64",
            "V64",
            Some("VECTOR"),
            vix(Some("ivf"), Some("dot"), &[]),
        )],
        ..Default::default()
    };
    let c = convert(&[ora], "oracle", "ahnlich", &Options::default()).unwrap();
    let t = &c.tables[0];
    assert_eq!(t.name, "emb");
    assert_eq!(ty(t, "key"), "vector(3)");
    assert_eq!(
        severity_of(&c, IssueCode::PrecisionLoss, Some("V64")),
        Some(Severity::Loss)
    );
    ddl("ahnlich", &c.tables);

    let es = TableSchema {
        kind: "index".into(),
        name: "docs".into(),
        columns: vec![col("emb", "dense_vector(4)")],
        indexes: vec![vector_index(
            "emb",
            "emb",
            None,
            vix(Some("flat"), Some("cosine"), &[]),
        )],
        ..Default::default()
    };
    let c = convert(&[es], "elasticsearch", "ahnlich", &Options::default()).unwrap();
    assert!(c.tables[0].indexes.is_empty(), "{:?}", c.tables[0].indexes);
    assert!(has(&c, IssueCode::IndexDropped, Some("emb"), "sin índice"));
    assert_eq!(
        severity_of(&c, IssueCode::IndexDropped, Some("emb")),
        Some(Severity::Info)
    );

    let bits = table(
        "fp",
        vec![not_null(col("id", "integer")), col("a", "vector(16)")],
        &["id"],
        vec![vector_index(
            "fp_a",
            "a",
            Some("hnsw"),
            vix(Some("hnsw"), Some("l1"), &[]),
        )],
    );
    let c = convert(&[bits], "postgres", "ahnlich", &Options::default()).unwrap();
    assert!(has(&c, IssueCode::IndexDropped, Some("fp_a"), "l1"));
    ddl("ahnlich", &c.tables);
}

/// Into the AI proxy: a text column is what the model embeds (the key),
/// the source's key a field with its predicate index, a vector a text
/// field without its index, and the store keeps its inputs with the text
/// model; the AI driver's script takes it. And back into PostgreSQL.
#[test]
fn a_table_into_the_ai_proxy_and_back() {
    let t = table(
        "notas",
        vec![
            not_null(col("id", "integer")),
            col("n", "integer"),
            not_null(col("body", "text")),
            col("lang", "character(2)"),
            col("emb", "vector(3)"),
        ],
        &["id"],
        vec![
            index("notas_lang", &["lang"], None, false),
            vector_index(
                "notas_emb",
                "emb",
                Some("hnsw"),
                vix(Some("hnsw"), Some("cosine"), &[]),
            ),
        ],
    );
    let c = convert(&[t], "postgres", "ahnlich-ai", &Options::default()).unwrap();
    let n = &c.tables[0];
    assert_eq!(target_of(&c, "body"), "key");
    assert_eq!(n.primary_key.as_ref().unwrap().columns, ["key"]);
    assert_eq!(ty(n, "emb"), "string");
    assert!(has(
        &c,
        IssueCode::IndexDropped,
        Some("notas_emb"),
        "vector"
    ));
    assert!(has(&c, IssueCode::PrimaryKeyDropped, None, "(id)"));
    assert!(index_on(n, "id", false).is_some() && index_on(n, "lang", false).is_some());
    assert!(has(&c, IssueCode::OptionAdded, None, "all-minilm-l6-v2"));
    assert!(!has(&c, IssueCode::NullabilityChanged, Some("body"), ""));
    assert_eq!(n.options["store_original"], "true");
    let script = ddl("ahnlich-ai", &c.tables);
    assert_eq!(
        create_line(&script),
        "CREATESTORE notas QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang, id) STOREORIGINAL",
        "{script}"
    );
    // Back: the key is text, the store's options stay behind.
    let pg = convert(&c.tables, "ahnlich-ai", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "key"), "text");
    assert_eq!(p.primary_key.as_ref().unwrap().columns, ["key"]);
    ddl("postgres", &pg.tables);

    // Only numbers: no input for a model, said; only bytes: images.
    let nums = table("m", vec![not_null(col("id", "integer"))], &["id"], vec![]);
    let c = convert(&[nums], "postgres", "ahnlich-ai", &Options::default()).unwrap();
    assert_eq!(
        severity_of(&c, IssueCode::TableChanged, None),
        Some(Severity::Dropped)
    );
    let pics = table(
        "fotos",
        vec![not_null(col("id", "integer")), col("foto", "bytea")],
        &["id"],
        vec![],
    );
    let c = convert(&[pics], "postgres", "ahnlich-ai", &Options::default()).unwrap();
    assert_eq!(target_of(&c, "foto"), "key");
    assert_eq!(c.tables[0].options["index_model"], "resnet-50");
    assert!(has(
        &c,
        IssueCode::NullabilityChanged,
        Some("foto"),
        "sin clave"
    ));
}

// ---- against a real Ahnlich ------------------------------------------------

type S = Box<dyn Session>;

const STORE: &str = "dbine_conv_docs";

async fn ahnlich() -> Option<S> {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_URL no está definida: se saltea");
        return None;
    };
    let mut cfg = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url,
        ..Default::default()
    };
    // The test server has no authentication, and so no TLS.
    cfg.options.insert("tls".into(), "false".into());
    let d = dbine_drivers::find("ahnlich").unwrap();
    Some(d.connect(&cfg, None).await.expect("ahnlich"))
}

async fn run(s: &mut S, q: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(q, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{q}: {e}"));
    out
}

async fn cleanup() {
    if let Some(mut s) = ahnlich().await {
        common::exec_quiet(&mut s, &[&format!("DROPSTORE {STORE} IF EXISTS")]).await;
    }
}

async fn scenario() {
    let mut s = ahnlich().await.unwrap();
    let mut src = pg_docs();
    src.name = STORE.into();
    let c = convert(&[src], "postgres", "ahnlich", &Options::default()).unwrap();
    for script in common::target_ddl("ahnlich", &c.tables) {
        run(&mut s, &script).await;
    }
    // An entry as a migration writes it: its vector, the fields as text.
    let d = dbine_drivers::find("ahnlich").unwrap();
    let key: Vec<f64> = (0..768).map(|i| f64::from(i % 7) / 8.0).collect();
    let insert = d
        .insert_script(
            &dbine_driver::ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: STORE.into(),
            },
            &[
                "key".into(),
                "id".into(),
                "title".into(),
                "lang".into(),
                "price".into(),
            ],
            &[vec![
                json!(key),
                json!(1),
                json!("uno"),
                json!("es"),
                json!(12.5),
            ]],
        )
        .unwrap();
    run(&mut s, &insert).await;
    // The predicate indexes take those values: the old key finds it.
    let out = run(&mut s, &format!("GETPRED (id = 1) IN {STORE}")).await;
    assert_eq!(out.results[0].rows.len(), 1, "{:?}", out.results);
    let lang = out.results[0]
        .columns
        .iter()
        .position(|c| c.name == "lang")
        .unwrap();
    assert_eq!(out.results[0].rows[0][lang], Value::from("es"));

    // Read back: what the conversion made, as Ahnlich reports it.
    let back = common::read(&mut s, &[STORE]).await;
    let t = back.first().expect("the store is read back");
    assert_eq!(common::col(t, "key").data_type, "vector(768)");
    assert_eq!(t.primary_key.as_ref().unwrap().columns, ["key"]);
    let h = algorithm_index(t, "hnsw");
    assert_eq!(h.metric.as_deref(), Some("cosine"));
    assert_eq!(
        h.params.get("ef_construction").map(String::as_str),
        Some("64")
    );
    for field in ["id", "title", "lang", "day"] {
        assert!(
            index_on(t, field, false).is_some(),
            "{field}: {:?}",
            t.indexes
        );
    }

    // And on to PostgreSQL: the vector and the fields.
    let pg = convert(&back, "ahnlich", "postgres", &Options::default()).unwrap();
    let p = &pg.tables[0];
    assert_eq!(ty(p, "key"), "vector(768)");
    assert_eq!(ty(p, "title"), "text");
    ddl("postgres", &pg.tables);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn live_pgvector_into_ahnlich_and_back() {
    if std::env::var("DBINE_TEST_AHNLICH_URL").is_err() {
        eprintln!("DBINE_TEST_AHNLICH_URL not set; skipping");
        return;
    }
    cleanup().await;
    let outcome = tokio::spawn(scenario()).await;
    cleanup().await;
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
