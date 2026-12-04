//! Editing against a real Milvus: the grid's scripts, filters and sort,
//! the designer's DDL read back, schema sync, transfers, write modes and
//! data compare's delta. Reads `DBINE_TEST_MILVUS_URL`; its collections are
//! `dbine_it_*` and dropped at the end, even when a check fails.

mod support;

use dbine_driver::{
    Cell, ColumnFilter, DdlParts, Driver, FilterOp, ObjectRef, ResultColumn, RowChange, Session,
    SortKey, TableSchema, TransferColumn, WriteMode, WriteSpec,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use support::*;

fn driver() -> Arc<dyn Driver> {
    dbine_driver_milvus::drivers().remove(0)
}

fn coll(name: &str) -> ObjectRef {
    object("collection", name)
}

/// The collection's entities by id: each a map of column to cell.
async fn entities(
    s: &mut Box<dyn Session>,
    name: &str,
) -> BTreeMap<String, BTreeMap<String, Value>> {
    let browse = s.browse_query(&coll(name), 10_000);
    let out = run(s, &browse).await.expect("browse");
    let r = &out.results[0];
    r.rows
        .iter()
        .map(|row| {
            let m: BTreeMap<String, Value> = r
                .columns
                .iter()
                .map(|c| c.name.clone())
                .zip(row.iter().cloned())
                .filter(|(_, v)| !v.is_null())
                .collect();
            (m["id"].to_string(), m)
        })
        .collect()
}

async fn types_of(s: &mut Box<dyn Session>, name: &str) -> Vec<ResultColumn> {
    let browse = s.browse_query(&coll(name), 1);
    let out = run(s, &browse).await.unwrap();
    out.results[0].columns.clone()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_edits_insert_update_and_delete() {
    let Some(url) = url() else { return };
    let a = "dbine_it_edit";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed(&mut s, a).await;
        let types = types_of(&mut s, a).await;
        let d = driver();
        // Insert: every kind of value, by the columns' types.
        let cols: Vec<ResultColumn> = [
            "id", "title", "ok", "meta", "tags", "emb", "half", "bin", "sp", "i8", "extra",
        ]
        .iter()
        .map(|n| {
            types
                .iter()
                .find(|t| t.name == *n)
                .cloned()
                .unwrap_or_else(|| panic!("{n}"))
        })
        .collect();
        let row = vec![
            json!("9007199254740995"),
            json!("cuatro"),
            json!(true),
            json!(r#"{"n":[1,2]}"#),
            json!(r#"["a","b"]"#),
            json!("[1,0,0,0]"),
            json!("[0.5,-1,2]"),
            json!("[0,1,0,0,0,0,0,0,0,0,0,0,0,0,0,1]"),
            json!("{2:0.5}/10"),
            json!("[-128,0,1,127]"),
            json!("nuevo"),
        ];
        let script = d.insert_script_typed(&coll(a), &cols, &[row]).unwrap();
        run(&mut s, &script).await.expect(&script);
        let all = entities(&mut s, a).await;
        let e = &all["\"9007199254740995\""];
        assert_eq!(e["title"], json!("cuatro"));
        assert_eq!(e["meta"], json!(r#"{"n":[1,2]}"#));
        assert_eq!(e["tags"], json!(r#"["a","b"]"#));
        assert_eq!(e["half"], json!("[0.5,-1,2]"));
        assert_eq!(e["bin"], json!("[0,1,0,0,0,0,0,0,0,0,0,0,0,0,0,1]"));
        assert_eq!(e["sp"], json!(r#"{"1":0.5}"#));
        assert_eq!(e["i8"], json!("[-128,0,1,127]"));
        assert_eq!(e["extra"], json!("nuevo"));
        assert_eq!(e["n"], json!(7), "the default");

        // Update: only what changed; the rest stays.
        let ch = RowChange {
            key: vec![("id".into(), json!("9007199254740995"))],
            set: vec![
                ("title".into(), json!("CUATRO")),
                ("price".into(), json!(1.25)),
                ("emb".into(), json!("[0,0,0,1]")),
            ],
            row: vec![],
            ..Default::default()
        };
        let script = d.update_script_typed(&coll(a), &[ch], &types).unwrap();
        run(&mut s, &script).await.expect(&script);
        let all = entities(&mut s, a).await;
        let e = &all["\"9007199254740995\""];
        assert_eq!(e["title"], json!("CUATRO"));
        assert_eq!(e["price"], json!(1.25));
        assert_eq!(e["emb"], json!("[0,0,0,1]"));
        assert_eq!(e["half"], json!("[0.5,-1,2]"), "untouched");
        assert_eq!(e["extra"], json!("nuevo"), "untouched");
        // A null clears a nullable field.
        let ch = RowChange {
            key: vec![("id".into(), json!(1))],
            set: vec![("price".into(), Value::Null)],
            row: vec![],
            ..Default::default()
        };
        run(
            &mut s,
            &d.update_script_typed(&coll(a), &[ch], &types).unwrap(),
        )
        .await
        .unwrap();
        assert!(!entities(&mut s, a).await["1"].contains_key("price"));

        // Delete by key, the big one and a small one.
        let script = d
            .delete_script_typed(
                &coll(a),
                &[
                    vec![("id".into(), json!("9007199254740995"))],
                    vec![("id".into(), json!(2))],
                ],
                &types,
            )
            .unwrap();
        run(&mut s, &script).await.expect(&script);
        let left: Vec<String> = entities(&mut s, a).await.into_keys().collect();
        assert_eq!(left, ["\"9007199254740993\"", "1"]);
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

fn filter(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
    ColumnFilter {
        column: column.into(),
        op,
        values,
        sql: None,
    }
}

async fn ids(s: &mut Box<dyn Session>, query: &str) -> Vec<Value> {
    let out = run(s, query).await.expect(query);
    let r = &out.results[0];
    let at = r.columns.iter().position(|c| c.name == "id").unwrap();
    r.rows.iter().map(|row| row[at].clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn grid_filters_and_sort_run_on_the_server() {
    let Some(url) = url() else { return };
    let a = "dbine_it_filter";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed(&mut s, a).await;
        let d = driver();
        let browse = s.browse_query(&coll(a), 100);
        let q = |fs: Vec<ColumnFilter>| d.filtered_browse(&browse, &fs).unwrap();
        let mut got = ids(
            &mut s,
            &q(vec![filter("title", FilterOp::Eq, vec![json!("uno")])]),
        )
        .await;
        assert_eq!(got, [json!(1)]);
        got = ids(&mut s, &q(vec![filter("price", FilterOp::IsNull, vec![])])).await;
        assert_eq!(got, [json!(2)]);
        got = ids(
            &mut s,
            &q(vec![filter("price", FilterOp::Ge, vec![json!(3.5)])]),
        )
        .await;
        got.sort_by_key(|v| v.to_string());
        assert_eq!(got, [json!("9007199254740993"), json!(1)]);
        got = ids(
            &mut s,
            &q(vec![filter("title", FilterOp::Contains, vec![json!("re")])]),
        )
        .await;
        assert_eq!(got, [json!("9007199254740993")]);
        got = ids(
            &mut s,
            &q(vec![filter(
                "title",
                FilterOp::StartsWith,
                vec![json!("d")],
            )]),
        )
        .await;
        assert_eq!(got, [json!(2)]);
        got = ids(
            &mut s,
            &q(vec![filter(
                "$meta.extra",
                FilterOp::Eq,
                vec![json!("dyn")],
            )]),
        )
        .await;
        assert_eq!(got, [json!(1)]);
        got = ids(&mut s, &q(vec![filter("extra", FilterOp::NotNull, vec![])])).await;
        assert_eq!(got.len(), 2);
        got = ids(
            &mut s,
            &q(vec![
                filter("id", FilterOp::In, vec![json!(1), json!(2)]),
                filter("ok", FilterOp::IsTrue, vec![]),
            ]),
        )
        .await;
        assert_eq!(got, [json!(1)]);
        let mut sql = filter("tags", FilterOp::Sql, vec![]);
        sql.sql = Some("array_contains(tags, \"z\")".into());
        got = ids(&mut s, &q(vec![sql])).await;
        assert_eq!(got, [json!("9007199254740993")]);
        // A vector can't be compared: the server says why.
        let e = run(
            &mut s,
            &q(vec![filter("emb", FilterOp::Eq, vec![json!("[1]")])]),
        )
        .await;
        assert!(e.is_err());

        // Sort, on the server where Milvus sorts (3.0 and later).
        let sorted = d
            .sorted_browse(
                &browse,
                &[SortKey {
                    column: "title".into(),
                    descending: true,
                }],
            )
            .unwrap();
        let version = s.server_version().await.unwrap();
        match run(&mut s, &sorted).await {
            Ok(out) => {
                let r = &out.results[0];
                let t = r.columns.iter().position(|c| c.name == "title").unwrap();
                let titles: Vec<&Value> = r.rows.iter().map(|row| &row[t]).collect();
                assert_eq!(titles, [&json!("uno"), &json!("tres"), &json!("dos")]);
            }
            Err(e) => assert!(
                e.to_string().contains("orderByFields llegó en Milvus 3.0"),
                "{version}: {e}"
            ),
        }
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

async fn schema_of(s: &mut Box<dyn Session>, name: &str) -> TableSchema {
    s.database_schema()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("{name} in the schema"))
}

fn ddl(t: &TableSchema) -> String {
    driver()
        .table_ddl(
            t,
            DdlParts {
                create: true,
                indexes: true,
                ..Default::default()
            },
        )
        .unwrap()
}

/// The DDL's requests, without its comments.
fn requests(t: &TableSchema) -> String {
    ddl(t)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A table as the designer writes one: every kind of field, a vector
/// index, a scalar one, and the collection's options.
fn designed(name: &str) -> TableSchema {
    let col = |n: &str, t: &str, nullable: bool| dbine_driver::ColumnDef {
        name: n.into(),
        data_type: t.into(),
        nullable,
        ..Default::default()
    };
    let mut title = col("title", "VarChar(100)", false);
    title
        .options
        .insert("enable_analyzer".into(), "true".into());
    title.comment = Some("el título".into());
    let mut cat = col("cat", "VarChar(20)", false);
    cat.options.insert("partition_key".into(), "true".into());
    let mut n = col("n", "Int32", false);
    n.default_value = Some("3".into());
    let mut t = TableSchema {
        kind: "collection".into(),
        name: name.into(),
        columns: vec![
            col("id", "Int64", false),
            title,
            cat,
            n,
            col("price", "Double", true),
            col("tags", "Array(Int64, 4)", false),
            col("emb", "FloatVector(4)", false),
            col("bits", "BinaryVector(8)", false),
        ],
        primary_key: Some(dbine_driver::KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        indexes: vec![
            dbine_driver::IndexDef {
                name: "emb_hnsw".into(),
                columns: vec!["emb".into()],
                vector: Some(dbine_driver::VectorIndex {
                    algorithm: Some("hnsw".into()),
                    metric: Some("ip".into()),
                    params: [("m", "24"), ("ef_construction", "100")]
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                }),
                ..Default::default()
            },
            dbine_driver::IndexDef {
                name: "bits".into(),
                columns: vec!["bits".into()],
                vector: Some(dbine_driver::VectorIndex {
                    algorithm: Some("bin_flat".into()),
                    metric: Some("jaccard".into()),
                    params: BTreeMap::new(),
                }),
                ..Default::default()
            },
            dbine_driver::IndexDef {
                name: "price_idx".into(),
                columns: vec!["price".into()],
                kind: Some("STL_SORT".into()),
                ..Default::default()
            },
        ],
        comment: Some("diseñada".into()),
        ..Default::default()
    };
    for (k, v) in [
        ("enableDynamicField", "true"),
        ("shardsNum", "2"),
        ("partitionsNum", "4"),
        ("consistencyLevel", "Strong"),
        ("collection.ttl.seconds", "0"),
        ("mmap.enabled", "false"),
    ] {
        t.options.insert(k.into(), v.into());
    }
    t
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designers_collection_reads_back_and_syncs_in_place() {
    let Some(url) = url() else { return };
    let (a, b) = ("dbine_it_design", "dbine_it_design_b");
    drop_all(&url, None, &[a, b], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        let t = designed(a);
        run(&mut s, &ddl(&t)).await.expect("the designer's DDL");
        // What it reads back is what the designer wrote.
        let back = schema_of(&mut s, a).await;
        // (but a field's description, which the REST API doesn't keep)
        assert!(ddl(&t).contains("descripción de un campo"));
        assert_eq!(requests(&back), requests(&t));
        // And writing it again makes the same collection.
        let mut copy = back.clone();
        copy.name = b.into();
        run(&mut s, &ddl(&copy)).await.expect("again");
        let mut again = schema_of(&mut s, b).await;
        again.name = a.into();
        assert_eq!(requests(&again), requests(&t));
        // It's loaded: the browse runs.
        let browse = s.browse_query(&coll(a), 10);
        run(&mut s, &browse).await.expect("loaded");

        // Sync: a field added, a VarChar widened, a field dropped, an
        // index changed, a property: in place.
        let mut new = back.clone();
        new.columns.push(dbine_driver::ColumnDef {
            name: "added".into(),
            data_type: "VarChar(10)".into(),
            nullable: true,
            ..Default::default()
        });
        new.columns[1].data_type = "VarChar(300)".into();
        // Fields are dropped from Milvus 3.0 on; 2.x refuses it, saying so.
        let version = s.server_version().await.unwrap();
        let drops = !version.starts_with("Milvus 2.");
        if drops {
            new.columns.retain(|c| c.name != "price");
        } else {
            let e = run(
                &mut s,
                &format!("POST /v2/vectordb/collections/fields/drop\n{{\"collectionName\":\"{a}\",\"fieldName\":\"price\"}}"),
            )
            .await
            .unwrap_err()
            .to_string();
            assert!(e.contains("llegó en Milvus 3.0"), "{e}");
        }
        new.indexes.retain(|i| i.name != "price_idx");
        new.indexes[0]
            .vector
            .as_mut()
            .unwrap()
            .params
            .insert("m".into(), "32".into());
        new.options
            .insert("collection.ttl.seconds".into(), "3600".into());
        // What can't change only warns.
        new.columns[3].default_value = Some("4".into());
        let sync = driver()
            .sync_script(&[dbine_driver::TableChange::Alter {
                old: back.clone(),
                new: new.clone(),
            }])
            .unwrap();
        assert!(
            sync.warnings.iter().any(|w| w.contains("«n»")),
            "{:?}",
            sync.warnings
        );
        for stmt in &sync.statements {
            run(&mut s, stmt).await.expect(stmt);
        }
        let after = schema_of(&mut s, a).await;
        let col = |t: &TableSchema, n: &str| t.columns.iter().find(|c| c.name == n).cloned();
        assert_eq!(col(&after, "title").unwrap().data_type, "VarChar(300)");
        assert!(col(&after, "added").unwrap().nullable);
        assert_eq!(col(&after, "price").is_none(), drops);
        assert_eq!(
            col(&after, "n").unwrap().default_value.as_deref(),
            Some("3")
        );
        assert!(!after.indexes.iter().any(|i| i.name == "price_idx"));
        let emb = after.indexes.iter().find(|i| i.name == "emb_hnsw").unwrap();
        assert_eq!(
            emb.vector
                .as_ref()
                .unwrap()
                .params
                .get("m")
                .map(String::as_str),
            Some("32")
        );
        assert_eq!(
            after
                .options
                .get("collection.ttl.seconds")
                .map(String::as_str),
            Some("3600")
        );
        // Loaded again at the end.
        run(&mut s, &browse).await.expect("loaded again");
        // Nothing left to do.
        let mut expected = new.clone();
        expected.columns[3].default_value = Some("3".into());
        let rest = driver()
            .sync_script(&[dbine_driver::TableChange::Alter {
                old: after,
                new: expected,
            }])
            .unwrap();
        assert!(rest.statements.is_empty(), "{:?}", rest.statements);
    };
    guarded(test, drop_all(&url, None, &[a, b], &[])).await;
}

/// Collects a read's batches.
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

/// Hands rows to a load, `n` at a time.
struct Rows(Vec<Vec<Cell>>, usize);

#[dbine_driver::async_trait]
impl dbine_driver::BatchSource for Rows {
    async fn next(&mut self) -> Option<dbine_driver::RowBatch> {
        if self.0.is_empty() {
            return None;
        }
        let n = self.0.len().min(self.1);
        Some(dbine_driver::RowBatch {
            rows: self.0.drain(..n).collect(),
            bytes: 0,
        })
    }
}

async fn read_all(s: &mut Box<dyn Session>, name: &str, filter: Option<String>) -> Collect {
    let sink = Arc::new(std::sync::Mutex::new(Collect::default()));
    let spec = dbine_driver::ReadSpec {
        table: coll(name),
        columns: None,
        filter,
    };
    let n = s.read_batches(&spec, sink.clone()).await.expect("read");
    let c = std::mem::take(&mut *sink.lock().unwrap());
    assert_eq!(n as usize, c.rows.len());
    c
}

fn load_spec(name: &str, columns: &[TransferColumn]) -> dbine_driver::LoadSpec {
    dbine_driver::LoadSpec {
        table: coll(name),
        columns: columns.iter().map(|c| c.name.clone()).collect(),
        table_lock: false,
        keep_identity: true,
        commit_rows: dbine_driver::LoadSpec::DEFAULT_COMMIT_ROWS,
        commit_bytes: dbine_driver::LoadSpec::DEFAULT_COMMIT_BYTES,
    }
}

/// `a`'s structure under another name, empty and loaded.
async fn empty_copy(s: &mut Box<dyn Session>, a: &str, b: &str) {
    let mut t = schema_of(s, a).await;
    t.name = b.into();
    run(s, &ddl(&t)).await.expect("the copy's structure");
}

/// `n` more entities after the seed's, for reads of several pages.
async fn more(s: &mut Box<dyn Session>, name: &str, n: usize) {
    for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
        let rows: Vec<String> = chunk
            .iter()
            .map(|i| {
                let id = 100 + i;
                format!(
                    r#"{{"id":{id},"title":"e{id}","ok":true,"meta":{{"i":{id}}},"tags":[],"emb":[{id},1,0,0],"half":[1,0,0],"bin":[1,0],"sp":{{"{i}":1}},"i8":[1,1,1,1]{}}}"#,
                    if id % 3 == 0 { format!(r#","k{}":{id}"#, id % 2) } else { String::new() }
                )
            })
            .collect();
        run(
            s,
            &format!(
                "POST /v2/vectordb/entities/insert\n{{\"collectionName\":\"{name}\",\"data\":[{}]}}",
                rows.join(",")
            ),
        )
        .await
        .expect("more");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn transfers_read_every_page_and_load_it_back() {
    let Some(url) = url() else { return };
    let (a, b) = ("dbine_it_xfer", "dbine_it_xfer_b");
    drop_all(&url, None, &[a, b], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed(&mut s, a).await;
        more(&mut s, a, 1_200).await;
        let read = read_all(&mut s, a, None).await;
        assert_eq!(read.rows.len(), 1_203, "every page");
        let names: Vec<&str> = read.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            &names[..12],
            ["id", "title", "price", "n", "ok", "meta", "tags", "emb", "half", "bin", "sp", "i8"]
        );
        // The dynamic keys, from every page.
        assert!(
            names.contains(&"extra") && names.contains(&"k0") && names.contains(&"k1"),
            "{names:?}"
        );
        let ids: Vec<&Cell> = read.rows.iter().map(|r| &r[0]).collect();
        let mut sorted = ids.clone();
        sorted.dedup();
        assert_eq!(sorted.len(), 1_203, "no entity twice");
        let first = read.rows.iter().find(|r| r[0] == Cell::Int(1)).unwrap();
        assert_eq!(first[8], Cell::Text("[0.5,0.25,1]".into()));
        assert_eq!(
            first[9],
            Cell::Text("[1,1,1,1,1,1,1,1,0,0,0,0,0,0,0,0]".into())
        );
        assert_eq!(first[10], Cell::Json(r#"{"1":0.5,"7":0.25}"#.into()));
        // A filter (a Milvus expression).
        let some = read_all(&mut s, a, Some("id < 100".into())).await;
        assert_eq!(some.rows.len(), 2);

        // Loaded into a copy of its structure: the same entities.
        empty_copy(&mut s, a, b).await;
        let n = s
            .bulk_load(
                &load_spec(b, &read.columns),
                &read.columns,
                &mut Rows(read.rows.clone(), 300),
                &|_| {},
            )
            .await
            .expect("load");
        assert_eq!(n, 1_203);
        let back = read_all(&mut s, b, None).await;
        let key = |c: &Collect| {
            let mut rows: Vec<String> = c
                .rows
                .iter()
                .map(|r| {
                    c.columns
                        .iter()
                        .zip(r)
                        .map(|(col, v)| format!("{}={v:?}", col.name))
                        .collect::<Vec<_>>()
                        .join(";")
                })
                .collect();
            rows.sort();
            rows
        };
        let mut cols_a: Vec<String> = read.columns.iter().map(|c| c.name.clone()).collect();
        let mut cols_b: Vec<String> = back.columns.iter().map(|c| c.name.clone()).collect();
        cols_a.sort();
        cols_b.sort();
        assert_eq!(cols_a, cols_b);
        assert_eq!(key(&back).len(), key(&read).len());
        let one = |c: &Collect, id: i64| {
            let r = c.rows.iter().find(|r| r[0] == Cell::Int(id)).unwrap();
            c.columns
                .iter()
                .map(|x| x.name.clone())
                .zip(r.iter().cloned())
                .collect::<BTreeMap<_, _>>()
        };
        for id in [1, 2, 9007199254740993, 150, 1299] {
            assert_eq!(one(&back, id), one(&read, id), "entity {id}");
        }

        // Data compare: the same on both sides, then a change on each kind.
        let spec = |name: &str| dbine_driver::DeltaSpec {
            table: coll(name),
            key: vec!["id".into()],
            columns: read.columns.iter().map(|c| c.name.clone()).collect(),
            buckets: dbine_driver::Buckets::Hash { n: 31 },
            depth: dbine_driver::DeltaDepth::Full,
            max_cores: 1,
        };
        let sa = s.delta_summary(&spec(a)).await.unwrap();
        let sb = s.delta_summary(&spec(b)).await.unwrap();
        assert!(dbine_driver::transfer::changed_buckets(&sa, &sb).is_empty());
        run(
            &mut s,
            &format!(
                r#"POST /v2/vectordb/entities/delete
{{"collectionName":"{b}","filter":"id in [150, 151]"}}

POST /v2/vectordb/entities/upsert
{{"collectionName":"{b}","partialUpdate":true,"data":[{{"id":1,"title":"cambiado"}}]}}

POST /v2/vectordb/entities/insert
{{"collectionName":"{b}","data":[{{"id":5000,"title":"sobra","ok":true,"meta":{{}},"tags":[],"emb":[1,1,1,1],"half":[1,1,1],"bin":[0,0],"sp":{{"1":1}},"i8":[1,1,1,1]}}]}}"#
            ),
        )
        .await
        .unwrap();
        let sb = s.delta_summary(&spec(b)).await.unwrap();
        let changed = dbine_driver::transfer::changed_buckets(&sa, &sb);
        assert!(!changed.is_empty() && changed.len() <= 4, "{changed:?}");
        let filter = driver().delta_filter(&spec(a), &changed).unwrap();
        let src = read_all(&mut s, a, Some(filter)).await;
        let r = s
            .delta_apply(
                &spec(b),
                &changed,
                &src.columns,
                &mut Rows(src.rows.clone(), 100),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.deleted), (2, 1, 1));
        let sb = s.delta_summary(&spec(b)).await.unwrap();
        assert!(dbine_driver::transfer::changed_buckets(&sa, &sb).is_empty());
    };
    guarded(test, drop_all(&url, None, &[a, b], &[])).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn write_modes_go_by_primary_key() {
    let Some(url) = url() else { return };
    let a = "dbine_it_write";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        assert_eq!(driver().write_modes(), WriteMode::ALL.to_vec());
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        seed(&mut s, a).await;
        let all = [
            "id", "title", "ok", "meta", "tags", "emb", "half", "bin", "sp", "i8",
        ];
        let cols: Vec<TransferColumn> = all
            .iter()
            .map(|n| TransferColumn {
                name: n.to_string(),
                type_name: String::new(),
                nullable: true,
            })
            .collect();
        let spec = |mode: WriteMode, cols: &[TransferColumn]| WriteSpec {
            table: coll(a),
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            key: if mode.needs_key() {
                vec!["id".into()]
            } else {
                vec![]
            },
            mode,
        };
        let row = |id: i64, title: &str| {
            vec![
                Cell::Int(id),
                Cell::Text(title.into()),
                Cell::Bool(true),
                Cell::Json("{}".into()),
                Cell::Json("[]".into()),
                Cell::Text("[1,2,3,4]".into()),
                Cell::Text("[1,2,3]".into()),
                Cell::Text("[0,0,0,0,0,0,0,0,1,1,1,1,1,1,1,1]".into()),
                Cell::Json(r#"{"4":2}"#.into()),
                Cell::Text("[1,2,3,4]".into()),
            ]
        };
        // Insert: new entities; a key that exists is refused.
        let r = s
            .write_rows(
                &spec(WriteMode::Insert, &cols),
                &cols,
                &mut Rows(vec![row(10, "diez")], 10),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated, r.atomic), (1, 0, false));
        let e = s
            .write_rows(
                &spec(WriteMode::Insert, &cols),
                &cols,
                &mut Rows(vec![row(1, "x")], 10),
                &|_| {},
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("ya existe"), "{e}");
        // Update: only the given fields of entities that exist.
        let two = &cols[..2];
        let r = s
            .write_rows(
                &spec(WriteMode::Update, two),
                two,
                &mut Rows(
                    vec![
                        vec![Cell::Int(1), Cell::Text("UNO".into())],
                        vec![Cell::Int(99), Cell::Text("no".into())],
                    ],
                    10,
                ),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (0, 1));
        let es = entities(&mut s, a).await;
        assert_eq!(es["1"]["title"], json!("UNO"));
        assert_eq!(es["1"]["emb"], json!("[0.1,0.2,0.3,0.4]"), "untouched");
        assert!(!es.contains_key("99"));
        // Upsert: updates and inserts.
        let r = s
            .write_rows(
                &spec(WriteMode::Upsert, &cols),
                &cols,
                &mut Rows(vec![row(2, "DOS"), row(11, "once")], 10),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.updated), (1, 1));
        let es = entities(&mut s, a).await;
        assert_eq!(es["2"]["title"], json!("DOS"));
        assert_eq!(es["11"]["title"], json!("once"));
        // Replace: only these.
        let r = s
            .write_rows(
                &spec(WriteMode::Replace, &cols),
                &cols,
                &mut Rows(vec![row(20, "veinte")], 10),
                &|_| {},
            )
            .await
            .unwrap();
        assert_eq!((r.inserted, r.deleted), (1, 5));
        let keys: Vec<String> = entities(&mut s, a).await.into_keys().collect();
        assert_eq!(keys, ["20"]);
        // The key has to be the primary key.
        let mut bad = spec(WriteMode::Update, two);
        bad.key = vec!["title".into()];
        assert!(s
            .write_rows(&bad, two, &mut Rows(vec![], 1), &|_| {})
            .await
            .is_err());
        // Read-only connections write nothing.
        let mut ro = connect(&cfg(&url, true), None).await.unwrap();
        assert!(ro
            .write_rows(
                &spec(WriteMode::Insert, &cols),
                &cols,
                &mut Rows(vec![row(30, "x")], 1),
                &|_| {}
            )
            .await
            .is_err());
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

/// What Milvus takes only its own way, written that way by the designer,
/// the grid, a load and a write: an index on a JSON field with its cast
/// type, a date without its time into a Timestamptz (its midnight UTC),
/// geometry as WKT (an EWKT's SRID left out), text past a VarChar's bytes
/// refused with the column and the limit, and the keys of an autoID
/// collection given by a load or a write (allowed for it, then as it was).
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn what_milvus_takes_its_own_way() {
    let Some(url) = url() else { return };
    let a = "dbine_it_ownway";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        let col = |name: &str, ty: &str, nullable: bool| dbine_driver::ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            auto_increment: name == "id",
            ..Default::default()
        };
        let t = TableSchema {
            kind: "collection".into(),
            name: a.into(),
            columns: vec![
                col("id", "Int64", false),
                col("ts", "Timestamptz", true),
                col("g", "Geometry", true),
                col("s", "VarChar(4)", true),
                col("meta", "JSON", true),
                col("v", "FloatVector(2)", false),
            ],
            primary_key: Some(dbine_driver::KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes: vec![dbine_driver::IndexDef {
                name: "meta_idx".into(),
                columns: vec!["meta".into()],
                kind: Some("INVERTED".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        // The JSON index, with the cast type Milvus asks for.
        run(&mut s, &ddl(&t)).await.expect("the designer's DDL");

        // The grid (Milvus makes the key).
        let types: Vec<ResultColumn> = [
            ("ts", "Timestamptz"),
            ("g", "Geometry"),
            ("s", "VarChar(4)"),
            ("meta", "JSON"),
            ("v", "FloatVector(2)"),
        ]
        .iter()
        .map(|(n, t)| ResultColumn {
            name: n.to_string(),
            type_name: t.to_string(),
            vector: None,
        })
        .collect();
        let names: Vec<String> = types.iter().map(|c| c.name.clone()).collect();
        let row = |ts: &str, g: &str, s: &str| -> Vec<Value> {
            names
                .iter()
                .map(|n| match n.as_str() {
                    "ts" => json!(ts),
                    "g" => json!(g),
                    "s" => json!(s),
                    "meta" => json!({"k": 1}),
                    "v" => json!("[1,2]"),
                    _ => Value::Null,
                })
                .collect()
        };
        let insert = driver()
            .insert_script_typed(
                &coll(a),
                &types,
                &[row("2024-01-31", "SRID=4326;POINT (1 2)", "ññ")],
            )
            .unwrap();
        run(&mut s, &insert).await.expect("the grid's insert");
        let too_long = driver().insert_script_typed(
            &coll(a),
            &types,
            &[row("2024-02-01", "POINT (3 4)", "ñññ")],
        );
        let e = match too_long {
            Err(e) => e.to_string(),
            Ok(script) => run(&mut s, &script).await.unwrap_err().to_string(),
        };
        assert!(
            e.contains("«s»") && e.contains("6 bytes") && e.contains("4 bytes"),
            "{e}"
        );

        // A load that keeps the keys, with a date and an EWKT.
        let cols: Vec<TransferColumn> = ["id", "ts", "g", "s", "v"]
            .iter()
            .map(|n| TransferColumn {
                name: n.to_string(),
                type_name: String::new(),
                nullable: true,
            })
            .collect();
        let rows = vec![vec![
            Cell::Int(77),
            Cell::Date("2024-03-01".into()),
            Cell::Text("SRID=3857;POINT (5 6)".into()),
            Cell::Text("ab".into()),
            Cell::Text("[3,4]".into()),
        ]];
        let n = s
            .bulk_load(&load_spec(a, &cols), &cols, &mut Rows(rows, 10), &|_| {})
            .await
            .expect("the load keeps the keys");
        assert_eq!(n, 1);
        // A write by key into it: the same, said.
        let spec = WriteSpec {
            table: coll(a),
            columns: cols.iter().map(|c| c.name.clone()).collect(),
            key: vec![],
            mode: WriteMode::Insert,
        };
        let r = s
            .write_rows(
                &spec,
                &cols,
                &mut Rows(
                    vec![vec![
                        Cell::Int(78),
                        Cell::Date("2024-03-02".into()),
                        Cell::Null,
                        Cell::Null,
                        Cell::Text("[5,6]".into()),
                    ]],
                    10,
                ),
                &|_| {},
            )
            .await
            .expect("the write keeps the keys");
        assert_eq!(r.inserted, 1);
        assert!(
            r.notes.iter().any(|n| n.contains("allow_insert_auto_id")),
            "{:?}",
            r.notes
        );
        // And the collection is as it was.
        let def = s.definition(&coll(a)).await.unwrap().unwrap();
        assert!(!def.contains("allow_insert_auto_id"), "{def}");

        let got = entities(&mut s, a).await;
        let by_ts = |ts: &str| {
            got.values()
                .find(|e| e.get("ts") == Some(&json!(ts)))
                .cloned()
        };
        let grid = by_ts("2024-01-31T00:00:00Z").unwrap_or_else(|| panic!("{got:?}"));
        assert_eq!(grid["g"], json!("POINT (1 2)"), "{grid:?}");
        let loaded = &got["77"];
        assert_eq!(loaded["ts"], json!("2024-03-01T00:00:00Z"), "{loaded:?}");
        assert_eq!(loaded["g"], json!("POINT (5 6)"), "{loaded:?}");
        assert_eq!(got["78"]["ts"], json!("2024-03-02T00:00:00Z"));
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}

/// The designer's DDL takes the indexes Milvus builds that it used to
/// refuse (HNSW and MinHash LSH on bits, IVF_RABITQ, HNSW_PRQ, SPARSE_WAND)
/// and the collection loads; what Milvus refuses (FLAT on an Int8Vector)
/// is refused before it's sent, with the indexes the type takes.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn the_designer_takes_every_index_milvus_builds() {
    let Some(url) = url() else { return };
    let a = "dbine_it_matrix";
    drop_all(&url, None, &[a], &[]).await;
    let test = async {
        let mut s = connect(&cfg(&url, false), None).await.unwrap();
        let col = |name: &str, ty: &str| dbine_driver::ColumnDef {
            name: name.into(),
            data_type: ty.into(),
            ..Default::default()
        };
        let vix =
            |col: &str, alg: &str, metric: &str, params: &[(&str, &str)]| dbine_driver::IndexDef {
                name: format!("{col}_idx"),
                columns: vec![col.into()],
                vector: Some(dbine_driver::VectorIndex {
                    algorithm: Some(alg.into()),
                    metric: Some(metric.into()),
                    params: params
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                }),
                ..Default::default()
            };
        let table =
            |cols: Vec<dbine_driver::ColumnDef>, ix: Vec<dbine_driver::IndexDef>| TableSchema {
                kind: "collection".into(),
                name: a.into(),
                columns: cols,
                primary_key: Some(dbine_driver::KeyDef {
                    name: None,
                    columns: vec!["id".into()],
                }),
                indexes: ix,
                ..Default::default()
            };
        let t = table(
            vec![
                col("id", "Int64"),
                col("bits", "BinaryVector(64)"),
                col("mh", "BinaryVector(64)"),
                col("rq", "FloatVector(16)"),
                col("prq", "FloatVector(16)"),
                col("sp", "SparseFloatVector"),
            ],
            vec![
                vix(
                    "bits",
                    "hnsw",
                    "jaccard",
                    &[("m", "8"), ("ef_construction", "32")],
                ),
                vix("mh", "minhash_lsh", "mhjaccard", &[]),
                vix("rq", "ivf_rabitq", "cosine", &[("lists", "4")]),
                vix("prq", "hnsw_prq", "l2", &[("m", "8")]),
                vix("sp", "sparse_wand", "ip", &[]),
            ],
        );
        run(&mut s, &ddl(&t))
            .await
            .expect("every index Milvus builds");
        // Loaded at the end of the script: the browse runs.
        let browse = s.browse_query(&coll(a), 10);
        run(&mut s, &browse).await.expect("loaded");
        let def = s.definition(&coll(a)).await.unwrap().unwrap();
        for want in [
            "\"HNSW\"",
            "\"MINHASH_LSH\"",
            "\"IVF_RABITQ\"",
            "\"HNSW_PRQ\"",
            "\"SPARSE_WAND\"",
        ] {
            assert!(def.contains(want), "{want}: {def}");
        }
        // What Milvus refuses never reaches it.
        let bad = table(
            vec![col("id", "Int64"), col("q", "Int8Vector(16)")],
            vec![vix("q", "flat", "l2", &[])],
        );
        let e = driver()
            .table_ddl(
                &bad,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("Int8Vector") && e.contains("FLAT") && e.contains("HNSW"),
            "{e}"
        );
    };
    guarded(test, drop_all(&url, None, &[a], &[])).await;
}
