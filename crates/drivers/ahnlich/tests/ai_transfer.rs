//! The AI proxy's transfers against a real `ahnlich-ai` (see `tests/ai.rs`
//! for the containers): reading a store's inputs and fields, loading raw
//! inputs the model embeds, writing by mode, sync by rows between two
//! stores, the app's clone, and what a store without `STOREORIGINAL`
//! can't do. Reads `DBINE_TEST_AHNLICH_AI_URL`; its stores are `dbine_ait_*`
//! and dropped at the end, even when a check fails.

use dbine_driver::transfer::{BatchSinkRef, Cell, DeltaDepth, DeltaSpec, LoadSpec, ReadSpec};
use dbine_driver::{
    kinds, ConnectionConfig, Driver, Error, ObjectRef, QueryOutcome, Session, TransferColumn,
    WriteMode, WriteSpec,
};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

fn cfg(url: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich-ai".into(),
        host: url.into(),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_ahnlich::drivers().remove(1)
}

fn store(name: &str) -> ObjectRef {
    ObjectRef {
        kind: kinds::COLLECTION.into(),
        schema: Some("public".into()),
        name: name.into(),
    }
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10_000, &mut out).await.expect(text);
    out
}

#[derive(Default)]
struct Collect {
    columns: Vec<TransferColumn>,
    rows: Vec<Vec<Cell>>,
}

impl dbine_driver::BatchSink for Collect {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn batch(&mut self, batch: dbine_driver::RowBatch) -> std::io::Result<()> {
        self.rows.extend(batch.rows);
        Ok(())
    }
}

struct Rows(Vec<Vec<Cell>>);

#[dbine_driver::async_trait]
impl dbine_driver::BatchSource for Rows {
    async fn next(&mut self) -> Option<dbine_driver::RowBatch> {
        if self.0.is_empty() {
            return None;
        }
        let n = self.0.len().min(2);
        Some(dbine_driver::RowBatch {
            rows: self.0.drain(..n).collect(),
            bytes: 0,
        })
    }
}

async fn read(
    s: &mut Box<dyn Session>,
    name: &str,
    columns: Option<Vec<String>>,
    filter: Option<String>,
) -> Result<Collect, Error> {
    let sink = Arc::new(Mutex::new(Collect::default()));
    let dyn_sink: BatchSinkRef = sink.clone();
    s.read_batches(
        &ReadSpec {
            table: store(name),
            columns,
            filter,
        },
        dyn_sink,
    )
    .await?;
    let mut c = sink.lock().unwrap();
    Ok(std::mem::take(&mut *c))
}

/// The store's entries as sorted `key | fields` lines.
async fn entries(s: &mut Box<dyn Session>, name: &str) -> Vec<String> {
    let all = read(s, name, None, None).await.unwrap();
    let names: Vec<String> = all.columns.iter().map(|c| c.name.clone()).collect();
    let mut out: Vec<String> = all
        .rows
        .iter()
        .map(|r| {
            let mut cells: Vec<String> = names
                .iter()
                .zip(r)
                .filter(|(_, c)| **c != Cell::Null)
                .map(|(n, c)| format!("{n}={c:?}"))
                .collect();
            cells.sort();
            cells.join(" ")
        })
        .collect();
    out.sort();
    out
}

fn text(s: &str) -> Cell {
    Cell::Text(s.into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn transfers_writes_sync_and_clone() {
    let Ok(url) = std::env::var("DBINE_TEST_AHNLICH_AI_URL") else {
        eprintln!("DBINE_TEST_AHNLICH_AI_URL not set; skipping");
        return;
    };
    let names = [
        "dbine_ait_a",
        "dbine_ait_b",
        "dbine_ait_copia",
        "dbine_ait_bare",
    ];
    let drop_all = || async {
        if let Ok(mut s) = driver().connect(&cfg(&url), None).await {
            for n in names {
                let mut out = QueryOutcome::default();
                let _ = s
                    .execute(&format!("DROPSTORE {n} IF EXISTS"), 10, &mut out)
                    .await;
            }
        }
    };
    drop_all().await;
    let result = AssertUnwindSafe(async {
        let (a, b, copia, bare) = (names[0], names[1], names[2], names[3]);
        let mut s = driver().connect(&cfg(&url), None).await.unwrap();
        let create = |n: &str, original: bool| {
            format!(
                "CREATESTORE {n} QUERYMODEL all-minilm-l6-v2 INDEXMODEL all-minilm-l6-v2 PREDICATES (lang) NONLINEARALGORITHMINDEX (hnsw {{distance: cosine}}){}",
                if original { " STOREORIGINAL" } else { "" }
            )
        };
        run(&mut s, &format!("{}\n{}", create(a, true), create(b, true))).await;

        // A load of raw texts: the model embeds them.
        let cols = vec![
            TransferColumn { name: "key".into(), type_name: "string".into(), nullable: false },
            TransferColumn { name: "lang".into(), type_name: "string".into(), nullable: true },
            TransferColumn { name: "n".into(), type_name: "integer".into(), nullable: true },
        ];
        let rows = vec![
            vec![text("the dog barks"), text("en"), Cell::Int(1)],
            vec![text("el gato duerme"), text("es"), Cell::Int(2)],
            vec![text("stock prices fell"), text("en"), Cell::Null],
        ];
        let spec = LoadSpec { table: store(a), columns: vec!["key".into(), "lang".into(), "n".into()], table_lock: false, keep_identity: false, commit_rows: 100, commit_bytes: 1 << 20 };
        let n = s.bulk_load(&spec, &cols, &mut Rows(rows), &|_| {}).await.unwrap();
        assert_eq!(n, 3);
        let found = run(&mut s, &format!("GETSIMN 1 WITH [falling share prices] USING cosinesimilarity IN {a}")).await;
        assert_eq!(found.results[0].rows[0][0], serde_json::json!("stock prices fell"));

        // Read: the inputs and every field, the indexed first.
        let all = read(&mut s, a, None, None).await.unwrap();
        let names_read: Vec<&str> = all.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names_read, ["key", "lang", "n"]);
        assert_eq!(all.columns[0].type_name, "string");
        assert_eq!(all.rows.len(), 3);

        // Writes by mode, by the input.
        let wcols = vec!["key".to_string(), "lang".to_string()];
        let w = |mode, rows: Vec<Vec<Cell>>| (WriteSpec { table: store(a), columns: wcols.clone(), key: vec!["key".into()], mode }, Rows(rows));
        let (spec, mut src) = w(WriteMode::Insert, vec![vec![text("the dog barks"), text("de")]]);
        assert!(s.write_rows(&spec, &cols[..2], &mut src, &|_| {}).await.is_err(), "insert of one that's there");
        let (spec, mut src) = w(WriteMode::Update, vec![vec![text("the dog barks"), text("en-us")], vec![text("not there"), text("x")]]);
        let r = s.write_rows(&spec, &cols[..2], &mut src, &|_| {}).await.unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        let (spec, mut src) = w(WriteMode::Upsert, vec![vec![text("a red apple"), text("en")]]);
        let r = s.write_rows(&spec, &cols[..2], &mut src, &|_| {}).await.unwrap();
        assert_eq!((r.inserted, r.updated), (1, 0));
        let dog = run(&mut s, &format!("GETKEY ([the dog barks]) IN {a}")).await;
        let row = &dog.results[0].rows[0];
        assert!(row.contains(&serde_json::json!("en-us")) && row.contains(&serde_json::json!("1")), "{row:?}");

        // Sync by rows into b, which has one the same, one changed and one extra.
        run(&mut s, &format!("SET (([the dog barks], {{lang: en-us, n: 1}}), ([el gato duerme], {{lang: pt}}), ([sobra], {{lang: x}})) IN {b}")).await;
        let cols_sync = vec!["key".to_string(), "lang".to_string(), "n".to_string()];
        let spec_of = |name: &str| DeltaSpec {
            table: store(name),
            key: vec!["key".into()],
            columns: cols_sync.clone(),
            buckets: dbine_driver::Buckets::Hash { n: 11 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        };
        let mut t = driver().connect(&cfg(&url), None).await.unwrap();
        let (sa, sb) = (spec_of(a), spec_of(b));
        let changed = dbine_driver::transfer::changed_buckets(&s.delta_summary(&sa).await.unwrap(), &t.delta_summary(&sb).await.unwrap());
        assert!(!changed.is_empty());
        let filter = driver().delta_filter(&sa, &changed).unwrap();
        let part = read(&mut s, a, Some(cols_sync.clone()), Some(filter)).await.unwrap();
        let r = t.delta_apply(&sb, &changed, &part.columns, &mut Rows(part.rows), &|_| {}).await.unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (2, 1, 1));
        assert_eq!(s.delta_summary(&sa).await.unwrap(), t.delta_summary(&sb).await.unwrap());
        assert_eq!(entries(&mut t, b).await, entries(&mut s, a).await);
        assert!(matches!(s.key_range(&store(a), "key").await, Err(Error::Unsupported(_))));

        // The app's clone: the store's models and indexes, then its entries.
        let endpoints = Arc::new(ConfigEndpoints { driver: driver(), config: cfg(&url), database: None });
        let req = CloneRequest { source: store(a), new_name: copia.into(), options: CloneOptions::default() };
        let report = clone_table(endpoints, req, &CloneControl::default(), |_| {}).await.expect("the clone");
        assert_eq!(report.rows, 4);
        assert_eq!(entries(&mut s, copia).await, entries(&mut s, a).await);
        assert_eq!(
            s.definition(&store(copia)).await.unwrap().unwrap().replace(copia, "x"),
            s.definition(&store(a)).await.unwrap().unwrap().replace(a, "x")
        );

        // Without STOREORIGINAL: the fields read, the inputs don't, and the
        // writes that need to know what's there say why.
        run(&mut s, &format!("{}\nSET (([hola], {{lang: es}})) IN {bare}", create(bare, false))).await;
        let fields = read(&mut s, bare, Some(vec!["lang".into()]), None).await.unwrap();
        assert_eq!(fields.rows, [vec![text("es")]]);
        let e = read(&mut s, bare, None, None).await.err().expect("no inputs to read");
        assert!(e.to_string().contains("STOREORIGINAL"), "{e}");
        let spec = WriteSpec { table: store(bare), columns: wcols.clone(), key: vec!["key".into()], mode: WriteMode::Upsert };
        let e = s.write_rows(&spec, &cols[..2], &mut Rows(vec![vec![text("hola"), text("pt")]]), &|_| {}).await;
        match e {
            Err(e) => assert!(e.to_string().contains("STOREORIGINAL"), "{e}"),
            Ok(r) => panic!("an upsert without the inputs: {r:?}"),
        }
        let spec = WriteSpec { mode: WriteMode::Replace, ..spec };
        let r = s.write_rows(&spec, &cols[..2], &mut Rows(vec![vec![text("chau"), text("es")]]), &|_| {}).await.unwrap();
        assert_eq!((r.deleted, r.inserted), (1, 1));
    })
    .catch_unwind()
    .await;
    drop_all().await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
