//! Transfers, writes by mode, the row sync and "Clonar tabla" (refused
//! on graph engines) against a real HelixDB. Reads `DBINE_TEST_HELIXDB_URL` (see `integration.rs`).

mod common;

use common::*;
use dbine_driver::transfer::{
    BatchSink, BatchSource, Buckets, Cell, DeltaDepth, DeltaSpec, LoadSpec, ReadSpec, RowBatch,
    TransferColumn,
};
use dbine_driver::{Driver, ObjectRef, Session, WriteMode, WriteSpec};
use dbine_transfer::clone_table::{
    clone_table, CloneControl, CloneOptions, CloneRequest, ConfigEndpoints,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Collect {
    columns: Vec<TransferColumn>,
    rows: Vec<Vec<Cell>>,
}

impl BatchSink for Collect {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }
    fn batch(&mut self, batch: RowBatch) -> std::io::Result<()> {
        self.rows.extend(batch.rows);
        Ok(())
    }
}

struct Once(Option<RowBatch>);

#[async_trait::async_trait]
impl BatchSource for Once {
    async fn next(&mut self) -> Option<RowBatch> {
        self.0.take()
    }
}

fn once(rows: Vec<Vec<Cell>>) -> Once {
    Once(Some(RowBatch { rows, bytes: 0 }))
}

async fn read(s: &mut Box<dyn Session>, label: &str, filter: Option<String>) -> Collect {
    let sink = Arc::new(Mutex::new(Collect::default()));
    s.read_batches(
        &ReadSpec {
            table: object("label", label),
            columns: None,
            filter,
        },
        sink.clone(),
    )
    .await
    .expect("read");
    let mut c = sink.lock().unwrap();
    std::mem::take(&mut *c)
}

/// The rows by their `code`, without `$id`, as name → cell.
fn by_code(c: &Collect) -> Vec<Vec<(String, Cell)>> {
    let mut rows: Vec<Vec<(String, Cell)>> = c
        .rows
        .iter()
        .map(|r| {
            let mut v: Vec<(String, Cell)> = c
                .columns
                .iter()
                .map(|x| x.name.clone())
                .zip(r.iter().cloned())
                .filter(|(n, _)| n != "$id")
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        })
        .collect();
    rows.sort_by_key(|r| format!("{:?}", r.iter().find(|(n, _)| n == "code")));
    rows
}

const SRC: &str = "dbine_it_xfer_src";
const DST: &str = "dbine_it_xfer_dst";
const COPY: &str = "dbine_it_xfer_src_copia";

fn vspec(label: &str) -> String {
    format!(
        r#"{{"node_vector":{{"label":"{label}","property":"emb","dimension":2,"metric":"cosine"}}}}"#
    )
}

fn node(code: &str, n: i64, emb: [f32; 2]) -> String {
    format!(
        r#"{{"query":{{"name":"{code}","root":{{"add_n":{{"label":"{SRC}","properties":[["code",{{"value":{{"string":"{code}"}}}}],["n",{{"value":{{"i64":{n}}}}}],["at",{{"value":{{"date_time":1700000000000}}}}],["tags",{{"value":{{"string_array":["a","b"]}}}}],["meta",{{"value":{{"object":{{"k":{{"i64":1}}}}}}}}],["emb",{{"value":{{"f32_array":[{},{}]}}}}]]}}}}}}}}"#,
        emb[0], emb[1]
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn reads_loads_writes_syncs_and_clones() {
    let Some(url) = url() else { return };
    let specs = [vspec(SRC), vspec(DST), vspec(COPY)];
    let specs_ref: Vec<&str> = specs.iter().map(String::as_str).collect();
    clean(&url, &[SRC, DST, COPY], &[], &specs_ref).await;
    let result = AssertUnwindSafe(async {
        let mut s = connect(&cfg(&url, false)).await.expect("connect");
        let entries = [
            node("a", 1, [1.0, 0.5]),
            node("b", 2, [0.25, 1.0]),
            node("c", 3, [0.5, 0.5]),
        ];
        run(
            &mut s,
            &format!(
                r#"POST /v2/query
{{"request_type":"write","query":{{"write":{{"entries":[{}],"returns":["a","b","c"]}}}}}}"#,
                entries.join(",")
            ),
        )
        .await
        .expect("seed");
        run(&mut s, &create_index(&vspec(SRC)))
            .await
            .expect("index");
        run(&mut s, &create_index(&vspec(DST)))
            .await
            .expect("index");
        eventually("the vector index", || async {
            let mut s = connect(&cfg(&url, false)).await.unwrap();
            s.columns(&object("label", SRC))
                .await
                .unwrap()
                .iter()
                .any(|c| c.data_type == "vector(2)")
        })
        .await;

        // The read: typed cells, every property.
        let src = read(&mut s, SRC, None).await;
        let names: Vec<(&str, &str)> = src
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("$id", "id"),
                ("at", "date_time"),
                ("code", "string"),
                ("meta", "object"),
                ("n", "integer"),
                ("tags", "array"),
                ("emb", "vector(2)")
            ]
        );
        assert_eq!(src.rows.len(), 3);
        let a = &src.rows[0];
        assert!(matches!(a[0], Cell::UInt(_)));
        assert_eq!(
            a[1],
            Cell::DateTimeTz("2023-11-14 22:13:20.000+00:00".into())
        );
        assert_eq!(a[3], Cell::Json(r#"{"k":1}"#.into()));
        assert_eq!(a[5], Cell::Json(r#"["a","b"]"#.into()));
        assert_eq!(a[6], Cell::Text("[1,0.5]".into()));

        // A filter: a native predicate.
        let only_b = read(
            &mut s,
            SRC,
            Some(
                r#"{"eq":{"left":{"property":"code"},"right":{"constant":{"string":"b"}}}}"#.into(),
            ),
        )
        .await;
        assert_eq!(only_b.rows.len(), 1);

        // The load: the same rows in another label, with new ids.
        let spec = LoadSpec {
            table: object("label", DST),
            columns: src.columns.iter().map(|c| c.name.clone()).collect(),
            table_lock: false,
            keep_identity: false,
            commit_rows: LoadSpec::DEFAULT_COMMIT_ROWS,
            commit_bytes: LoadSpec::DEFAULT_COMMIT_BYTES,
        };
        let n = s
            .bulk_load(&spec, &src.columns, &mut once(src.rows.clone()), &|_| {})
            .await
            .expect("load");
        assert_eq!(n, 3);
        let dst = read(&mut s, DST, None).await;
        assert_eq!(by_code(&dst), by_code(&src));

        // Writes by mode, keyed by `code`.
        let cols: Vec<TransferColumn> = ["code", "n"]
            .iter()
            .map(|c| TransferColumn {
                name: c.to_string(),
                type_name: if *c == "n" {
                    "integer".into()
                } else {
                    "string".into()
                },
                nullable: true,
            })
            .collect();
        let write = |mode: WriteMode| WriteSpec {
            table: object("label", DST),
            columns: vec!["code".into(), "n".into()],
            key: vec!["code".into()],
            mode,
        };
        let r = s
            .write_rows(
                &write(WriteMode::Update),
                &cols,
                &mut once(vec![
                    vec![Cell::Text("a".into()), Cell::Int(10)],
                    vec![Cell::Text("zz".into()), Cell::Int(99)],
                ]),
                &|_| {},
            )
            .await
            .expect("update");
        assert_eq!((r.updated, r.inserted), (1, 0));
        let r = s
            .write_rows(
                &write(WriteMode::Upsert),
                &cols,
                &mut once(vec![
                    vec![Cell::Text("b".into()), Cell::Int(20)],
                    vec![Cell::Text("d".into()), Cell::Int(4)],
                ]),
                &|_| {},
            )
            .await
            .expect("upsert");
        assert_eq!((r.updated, r.inserted), (1, 1));
        let out = run(
            &mut s,
            &format!("MATCH (x:{DST}) RETURN x.code AS code, x.n AS n ORDER BY code"),
        )
        .await
        .unwrap();
        let got: Vec<String> = out.results[0]
            .rows
            .iter()
            .map(|r| format!("{}={}", r[0].as_str().unwrap(), r[1]))
            .collect();
        assert_eq!(got, ["a=10", "b=20", "c=3", "d=4"]);

        // The row sync: DST back to what SRC has, matched by `code`.
        let delta = DeltaSpec {
            table: object("label", SRC),
            key: vec!["code".into()],
            columns: src
                .columns
                .iter()
                .map(|c| c.name.clone())
                .filter(|c| c != "$id")
                .collect(),
            buckets: Buckets::Hash { n: 11 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        };
        let src_sum = s.delta_summary(&delta).await.unwrap();
        let dst_spec = DeltaSpec {
            table: object("label", DST),
            ..delta.clone()
        };
        let dst_sum = s.delta_summary(&dst_spec).await.unwrap();
        let changed = dbine_driver::transfer::changed_buckets(&src_sum, &dst_sum);
        assert!(!changed.is_empty());
        let driver = &dbine_driver_helixdb::drivers()[0];
        let changed_rows = read(
            &mut s,
            SRC,
            Some(driver.delta_filter(&delta, &changed).unwrap()),
        )
        .await;
        let names: Vec<String> = changed_rows
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect();
        let r = s
            .delta_apply(
                &dst_spec,
                &changed,
                &changed_rows.columns,
                &mut once(changed_rows.rows.clone()),
                &|_| {},
            )
            .await
            .expect("apply");
        assert_eq!((r.inserted, r.updated, r.deleted), (0, 2, 1), "{names:?}");
        let dst_sum = s.delta_summary(&dst_spec).await.unwrap();
        assert_eq!(dst_sum, src_sum);
        // `$id` can't be the key.
        let by_id = DeltaSpec {
            key: vec!["$id".into()],
            ..delta.clone()
        };
        assert!(s.delta_summary(&by_id).await.is_err());

        // Replace: only these rows.
        let r = s
            .write_rows(
                &write(WriteMode::Replace),
                &cols,
                &mut once(vec![vec![Cell::Text("solo".into()), Cell::Int(1)]]),
                &|_| {},
            )
            .await
            .expect("replace");
        assert_eq!((r.deleted, r.inserted), (3, 1));

        // "Clonar tabla": the app refuses it on graph engines (a label's
        // nodes don't go without their edges), before touching anything.
        let endpoints = Arc::new(ConfigEndpoints {
            driver: dbine_driver_helixdb::drivers().remove(0) as Arc<dyn Driver>,
            config: cfg(&url, false),
            database: None,
        });
        let req = CloneRequest {
            source: ObjectRef {
                kind: "label".into(),
                schema: None,
                name: SRC.into(),
            },
            new_name: COPY.into(),
            options: CloneOptions::default(),
        };
        let e = clone_table(endpoints, req, &CloneControl::default(), |_| {})
            .await
            .unwrap_err();
        assert!(e.to_string().contains("grafos"), "{e}");
        assert!(s
            .list_objects()
            .await
            .unwrap()
            .iter()
            .all(|o| o.name != COPY));
    })
    .catch_unwind()
    .await;
    clean(&url, &[SRC, DST, COPY], &[], &specs_ref).await;
    if let Err(p) = result {
        std::panic::resume_unwind(p);
    }
}
