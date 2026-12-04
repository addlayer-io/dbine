//! The value viewer's read of one field (`Session::cell_value`) on
//! MongoDB, and the bytes "Cargar desde archivo…" writes into a `binData`
//! field: against a real server, a BinData and a long string read whole up
//! to the viewer's limit and cut past it (the grid's own browse shows the
//! BinData cut at 1 KiB), a key with quotes and a backslash, a collection
//! name with them too, a missing document, and a file's bytes written back
//! as a BinData. The command it writes is tested in `ddl.rs`.
//!
//! ```sh
//! DBINE_TEST_MONGODB_URL='mongodb://root:secret@localhost:25201/?authSource=admin' \
//!   cargo test -p dbine-driver-mongodb --test cell_value -- --ignored --nocapture
//! ```

use base64::Engine as _;
use dbine_driver::{
    CellRequest, ConnectionConfig, ObjectRef, QueryOutcome, ResultColumn, RowChange, Session,
};
use serde_json::{json, Value};

fn cfg() -> Option<ConnectionConfig> {
    let url = std::env::var("DBINE_TEST_MONGODB_URL").ok()?;
    let mut c = ConnectionConfig {
        driver: "mongodb".into(),
        database: "dbine_cv".into(),
        ..Default::default()
    };
    c.options.insert("connection_string".into(), url);
    Some(c)
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, 10, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{e}\n---\n{}", &text[..text.len().min(300)]));
    assert!(out.error.is_none(), "{:?}", out.error);
    out
}

fn coll(name: &str) -> ObjectRef {
    ObjectRef {
        kind: "collection".into(),
        schema: None,
        name: name.into(),
    }
}

fn load(hex: &str) -> RowChange {
    RowChange {
        key: vec![("_id".into(), json!(1))],
        set: vec![("b".into(), json!(format!("0x{hex}")))],
        ..Default::default()
    }
}

fn types() -> [ResultColumn; 2] {
    [
        ResultColumn::new("_id", "int"),
        ResultColumn::new("b", "binData"),
    ]
}

#[test]
fn whole_hex_writes_a_binary_column() {
    for d in dbine_driver_mongodb::drivers() {
        assert!(
            d.supports_cell_value() && d.writes_binary_hex(),
            "{}",
            d.info().id
        );
    }
    let d = dbine_driver_mongodb::drivers().remove(0);
    let up = d
        .update_script_typed(&coll("docs"), &[load("00FF")], &types())
        .unwrap();
    assert_eq!(
        up,
        r#"db.getCollection("docs").updateOne({ "_id": 1 }, { $set: { "b": BinData(0, "AP8=") } })"#
    );
    // Untyped, or a value cut at 1 KiB: a string, as before.
    let up = d.update_script(&coll("docs"), &[load("00FF")]).unwrap();
    assert!(up.contains(r#""b": "0x00FF""#), "{up}");
    let up = d
        .update_script_typed(&coll("docs"), &[load("00…")], &types())
        .unwrap();
    assert!(up.contains(r#""b": "0x00…""#), "{up}");
    let ins = d
        .insert_script_typed(&coll("docs"), &types(), &[vec![json!(1), json!("0x00FF")]])
        .unwrap();
    assert!(ins.contains(r#""b": BinData(0, "AP8=")"#), "{ins}");
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_MONGODB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_mongodb::drivers().remove(0);
    let mut s = d.connect(&c, Some("dbine_cv")).await.unwrap();
    let name = "c\"o'l;\\";
    let quoted = Value::String(name.into()).to_string();
    let _ = run(&mut s, &format!("db.getCollection({quoted}).drop()")).await;
    let bytes: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let text = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            "db.getCollection({quoted}).insertMany([{{ _id: 1, b: BinData(0, \"{b64}\"), t: \"{text}\" }}, {{ _id: \"a'b\\\"c\\\\d;e\", t: \"hostil\" }}])"
        ),
    )
    .await;
    // The grid's browse cuts the BinData at 1 KiB.
    let out = run(
        &mut s,
        &format!("db.getCollection({quoted}).find({{ _id: 1 }})"),
    )
    .await;
    let r = &out.results[0];
    let at = r.columns.iter().position(|c| c.name == "b").unwrap();
    assert!(r.rows[0][at].as_str().unwrap().ends_with('…'));
    assert_eq!(r.columns[at].type_name, "binData");

    let req = |id: Value, field: &str, max_bytes: u64| CellRequest {
        table: coll(name),
        key: vec![("_id".into(), id)],
        column: field.into(),
        types: vec![],
        max_bytes,
    };
    let v = s.cell_value(&req(json!(1), "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req(json!(1), "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req(json!(1), "t", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s.cell_value(&req(json!(1), "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    let v = s
        .cell_value(&req(json!("a'b\"c\\d;e"), "t", 1 << 20))
        .await
        .unwrap();
    assert_eq!((v.value, v.found), (json!("hostil"), true));
    let v = s.cell_value(&req(json!(99), "b", 1 << 20)).await.unwrap();
    assert!(!v.found);

    // A hostile key never reaches the server: no JavaScript runs (the
    // sleep would take 10 s), no operator matches the first document.
    let started = std::time::Instant::now();
    for key in [
        vec![("$where".to_string(), json!("sleep(10000)||true"))],
        vec![("_id".to_string(), json!({"$ne": null}))],
        vec![("_id".to_string(), json!({"$gt": 0}))],
    ] {
        let r = CellRequest {
            table: coll(name),
            key: key.clone(),
            column: "t".into(),
            types: vec![],
            max_bytes: 1 << 20,
        };
        let e = s.cell_value(&r).await;
        assert!(
            matches!(e, Err(dbine_driver::Error::Unsupported(_))),
            "{key:?}: {e:?}"
        );
    }
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let r = CellRequest {
        table: coll(name),
        key: vec![("_id".to_string(), json!({"a": {"$ne": null}}))],
        column: "t".into(),
        types: vec![],
        max_bytes: 1 << 20,
    };
    assert!(matches!(
        s.cell_value(&r).await,
        Err(dbine_driver::Error::Unsupported(_))
    ));

    // A compound `_id`, a document with no operator, reads its document.
    run(
        &mut s,
        &format!("db.getCollection({quoted}).insertOne({{ _id: {{ b: 2, a: [1, \"x\"] }}, t: \"compuesto\" }})"),
    )
    .await;
    let r = CellRequest {
        table: coll(name),
        key: vec![("_id".to_string(), json!({"b": 2, "a": [1, "x"]}))],
        column: "t".into(),
        types: vec![],
        max_bytes: 1 << 20,
    };
    let v = s.cell_value(&r).await.unwrap();
    assert_eq!((v.value, v.found), (json!("compuesto"), true));

    // A file's bytes loaded into the BinData read back as those bytes.
    let up = d
        .update_script_typed(&coll(name), &[load(&hex)], &types())
        .unwrap();
    run(&mut s, &up).await;
    let v = s.cell_value(&req(json!(1), "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));

    let _ = run(&mut s, &format!("db.getCollection({quoted}).drop()")).await;
}

/// The grid's own key for a row, as the web builds it: the driver's exact
/// `_id` for the row (`row_keys`) when it gave one, else the `_id` cell.
fn grid_key(r: &dbine_driver::StatementResult, row: usize) -> Value {
    if let Some(id) = r
        .row_keys
        .as_ref()
        .and_then(|k| k.get(row))
        .and_then(|k| k.get("_id"))
    {
        return id.clone();
    }
    let at = r.columns.iter().position(|c| c.name == "_id").unwrap();
    r.rows[row][at].clone()
}

/// A compound `_id` against a real server: the browse shows each `_id` as
/// relaxed JSON, as before, and gives the rows' exact keys apart (an
/// ObjectId, a date and a long past 2^53 in Extended JSON); the grid's key
/// reads a cut value whole, edits a field and deletes the row, each
/// touching only that document: not the one whose `_id` has the same
/// fields in another order, nor the one whose `_id` is a string that reads
/// like a document. A file loaded as bytes into a field typed as text is a
/// BinData, an empty one too.
#[tokio::test]
#[ignore]
async fn compound_id_reads_edits_and_deletes() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_MONGODB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_mongodb::drivers().remove(0);
    let mut s = d.connect(&c, Some("dbine_cv")).await.unwrap();
    let name = "dbine_cv_compound";
    let target = coll(name);
    let _ = run(&mut s, &format!("db.getCollection(\"{name}\").drop()")).await;
    let long = format!("{}ñ", "x".repeat(70_000));
    run(
        &mut s,
        &format!(
            r#"db.getCollection("{name}").insertMany([
  {{ _id: {{ a: 1, b: "x" }}, t: "{long}", n: 1 }},
  {{ _id: {{ b: "x", a: 1 }}, t: "orden", n: 4 }},
  {{ _id: {{ u: ObjectId("65a1b2c3d4e5f60718293a4b"), d: ISODate("2024-01-31T13:45:00Z"), l: NumberLong("9007199254740993") }}, t: "tipado", n: 3 }},
  {{ _id: '{{"a":1}}', t: "texto", n: 2 }}
])"#
        ),
    )
    .await;

    let out = run(&mut s, &format!("db.getCollection(\"{name}\").find({{}})")).await;
    let r = &out.results[0];
    // The cells and the column as before: relaxed JSON, no type.
    assert_eq!(r.columns[0].type_name, "");
    assert_eq!(
        r.rows[2][0],
        json!(
            r#"{"u":"65a1b2c3d4e5f60718293a4b","d":"2024-01-31 13:45:00","l":"9007199254740993"}"#
        )
    );
    let ids: Vec<Value> = (0..r.rows.len()).map(|i| grid_key(r, i)).collect();
    assert_eq!(ids[0], json!({"a": 1, "b": "x"}));
    assert_eq!(
        serde_json::to_string(&ids[1]).unwrap(),
        r#"{"b":"x","a":1}"#,
        "the field order is kept"
    );
    assert_eq!(
        ids[2],
        json!({"u": {"$oid": "65a1b2c3d4e5f60718293a4b"}, "d": {"$date": "2024-01-31T13:45:00Z"}, "l": {"$numberLong": "9007199254740993"}})
    );
    // The string `_id`: no exact key, its cell is the key.
    assert_eq!(r.row_keys.as_ref().unwrap()[3], Value::Null);
    let text_id = json!("{\"a\":1}");
    assert_eq!(ids[3], text_id);

    let req = |id: &Value, field: &str, max_bytes: u64| CellRequest {
        table: target.clone(),
        key: vec![("_id".into(), id.clone())],
        column: field.into(),
        types: vec![],
        max_bytes,
    };
    // The cut value, read whole by the document; each key its own row.
    let v = s.cell_value(&req(&ids[0], "t", 1 << 20)).await.unwrap();
    assert_eq!(
        (&v.value, v.found, v.truncated),
        (&json!(long), true, false)
    );
    let v = s.cell_value(&req(&ids[0], "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    for (id, want) in [(&ids[1], "orden"), (&ids[2], "tipado"), (&text_id, "texto")] {
        let v = s.cell_value(&req(id, "t", 1 << 20)).await.unwrap();
        assert_eq!((v.value, v.found), (json!(want), true), "{id}");
    }

    let n_of = |out: &QueryOutcome| -> Vec<i64> {
        let r = &out.results[0];
        let at = r.columns.iter().position(|c| c.name == "n").unwrap();
        r.rows.iter().map(|row| row[at].as_i64().unwrap()).collect()
    };
    let all_n = format!("db.getCollection(\"{name}\").find({{}}).sort({{ n: 1 }})");
    // An edit by each document's key, then by the string's.
    let types = r.columns.clone();
    for (id, n) in [(&ids[0], 10), (&ids[2], 30), (&text_id, 20)] {
        let up = d
            .update_script_typed(
                &target,
                &[RowChange {
                    key: vec![("_id".into(), id.clone())],
                    set: vec![("n".into(), json!(n))],
                    ..Default::default()
                }],
                &types,
            )
            .unwrap();
        run(&mut s, &up).await;
    }
    assert_eq!(n_of(&run(&mut s, &all_n).await), [4, 10, 20, 30]);

    // A file loaded as bytes into a field the results type as text.
    for (hex, b64) in [("", ""), ("00FF", "AP8=")] {
        let up = d
            .update_script_typed(
                &target,
                &[RowChange {
                    key: vec![("_id".into(), ids[1].clone())],
                    set: vec![("t".into(), json!(format!("0x{hex}")))],
                    binary: vec!["t".into()],
                    ..Default::default()
                }],
                &types,
            )
            .unwrap();
        run(&mut s, &up).await;
        let check = run(
            &mut s,
            &format!(
                "db.getCollection(\"{name}\").countDocuments({{ _id: {{ b: \"x\", a: 1 }}, t: BinData(0, \"{b64}\") }})"
            ),
        )
        .await;
        assert_eq!(check.results[0].rows[0][0], json!(1), "0x{hex}");
    }

    // The delete takes that document only.
    let del = d
        .delete_script_typed(&target, &[vec![("_id".into(), ids[0].clone())]], &types)
        .unwrap();
    run(&mut s, &del).await;
    assert_eq!(n_of(&run(&mut s, &all_n).await), [4, 20, 30]);
    let v = s.cell_value(&req(&ids[0], "t", 1 << 20)).await.unwrap();
    assert!(!v.found);
    let v = s.cell_value(&req(&text_id, "t", 1 << 20)).await.unwrap();
    assert_eq!((v.value, v.found), (json!("texto"), true));

    // Numbers as JavaScript gives them back: a long the JSON writes as a
    // plain number goes as an int, a whole double as an int too; MongoDB
    // compares numbers of every type by value inside a document.
    run(
        &mut s,
        &format!(r#"db.getCollection("{name}").insertOne({{ _id: {{ l: NumberLong(5), f: 2.0 }}, t: "numeros" }})"#),
    )
    .await;
    let out = run(
        &mut s,
        &format!("db.getCollection(\"{name}\").find({{ t: \"numeros\" }})"),
    )
    .await;
    let id = grid_key(&out.results[0], 0);
    assert_eq!(serde_json::to_string(&id).unwrap(), r#"{"l":5,"f":2.0}"#);
    let as_js = json!({"l": 5, "f": 2});
    let v = s.cell_value(&req(&as_js, "t", 1 << 20)).await.unwrap();
    assert_eq!((v.value, v.found), (json!("numeros"), true));

    let _ = run(&mut s, &format!("db.getCollection(\"{name}\").drop()")).await;
}

/// Review of #320: a projection that trims `_id` showed `{a: 1}` for the
/// document `{a: 1, b: 2}`, and the grid's key then deleted the other
/// document, whose `_id` is `{a: 1}`. Only a `find` that keeps `_id` as
/// stored gives exact keys: with `"_id.a": 1`, a computed `_id`, `_id: 0`
/// or an `aggregate`, the grid's key is the cell's text, which finds no
/// document, and the other one stays.
#[tokio::test]
#[ignore]
async fn a_trimmed_or_computed_id_gives_no_key() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_MONGODB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_mongodb::drivers().remove(0);
    let mut s = d.connect(&c, Some("dbine_cv")).await.unwrap();
    let name = "dbine_cv_trimmed";
    let target = coll(name);
    let _ = run(&mut s, &format!("db.getCollection(\"{name}\").drop()")).await;
    run(
        &mut s,
        &format!(
            r#"db.getCollection("{name}").insertMany([
  {{ _id: {{ a: 1, b: 2 }}, n: 1, c: ObjectId("65a1b2c3d4e5f60718293a4b"), t: "x" }},
  {{ _id: {{ a: 1 }}, n: 9, c: ObjectId("65a1b2c3d4e5f60718293a4b"), t: "y" }}
])"#
        ),
    )
    .await;
    let count = |n: i64| format!("db.getCollection(\"{name}\").countDocuments({{ n: {n} }})");
    for query in [
        format!(
            r#"db.getCollection("{name}").find({{ _id: {{ a: 1, b: 2 }} }}, {{ "_id.a": 1, n: 1 }})"#
        ),
        format!(
            r#"db.getCollection("{name}").find({{ _id: {{ a: 1, b: 2 }} }}, {{ _id: {{ a: 1 }}, n: 1 }})"#
        ),
        format!(
            r#"db.getCollection("{name}").find({{ n: 1 }}, {{ _id: {{ $concat: ["$t", ""] }}, n: 1 }})"#
        ),
        format!(r#"db.getCollection("{name}").find({{ n: 1 }}, {{ _id: 0, n: 1 }})"#),
        format!(
            r#"db.getCollection("{name}").aggregate([{{ $match: {{ n: 1 }} }}, {{ $project: {{ _id: {{ a: "$_id.a" }}, n: 1 }} }}])"#
        ),
    ] {
        let out = run(&mut s, &query).await;
        let r = &out.results[0];
        assert!(r.row_keys.is_none(), "{query}");
        let Some(at) = r.columns.iter().position(|c| c.name == "_id") else {
            continue; // `_id: 0`: no key for the grid at all
        };
        let key = vec![("_id".to_string(), grid_key(r, 0))];
        assert!(key[0].1.is_string(), "{query}: {:?}", r.rows[0][at]);
        let v = s
            .cell_value(&CellRequest {
                table: target.clone(),
                key: key.clone(),
                column: "t".into(),
                types: vec![],
                max_bytes: 1 << 20,
            })
            .await
            .unwrap();
        assert!(!v.found, "{query}");
        let up = d
            .update_script(
                &target,
                &[RowChange {
                    key: key.clone(),
                    set: vec![("t".into(), json!("cambiado"))],
                    ..Default::default()
                }],
            )
            .unwrap();
        run(&mut s, &up).await;
        let del = d.delete_script(&target, &[key]).unwrap();
        run(&mut s, &del).await;
        for n in [1, 9] {
            assert_eq!(
                run(&mut s, &count(n)).await.results[0].rows[0][0],
                json!(1),
                "{query}"
            );
        }
    }
    // An `aggregate` that groups by a compound key shows it as relaxed
    // JSON, as every other nested value.
    let out = run(
        &mut s,
        &format!(r#"db.getCollection("{name}").aggregate([{{ $group: {{ _id: {{ c: "$c", a: "$_id.a" }}, k: {{ $sum: 1 }} }} }}])"#),
    )
    .await;
    let r = &out.results[0];
    assert!(r.row_keys.is_none());
    assert_eq!(
        r.rows[0][0],
        json!(r#"{"c":"65a1b2c3d4e5f60718293a4b","a":1}"#)
    );
    let untouched = run(
        &mut s,
        &format!("db.getCollection(\"{name}\").countDocuments({{ t: \"cambiado\" }})"),
    )
    .await;
    assert_eq!(untouched.results[0].rows[0][0], json!(0));

    let _ = run(&mut s, &format!("db.getCollection(\"{name}\").drop()")).await;
}

/// Review of #320: in a script with two `find`s, the grid edited the second
/// result's rows in the first `find`'s collection. Each result carries
/// where its statement starts (`offset`), which the grid reads its
/// collection from: with a document `_id: 1` in both collections, editing
/// the second result's row changes only the second collection's.
#[tokio::test]
#[ignore]
async fn each_result_of_a_script_edits_its_own_collection() {
    let Some(c) = cfg() else {
        eprintln!("DBINE_TEST_MONGODB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_mongodb::drivers().remove(0);
    let mut s = d.connect(&c, Some("dbine_cv")).await.unwrap();
    let (a, b) = ("dbine_cv_place_a", "dbine_cv_place_b");
    for name in [a, b] {
        let _ = run(&mut s, &format!("db.getCollection(\"{name}\").drop()")).await;
        run(
            &mut s,
            &format!("db.getCollection(\"{name}\").insertOne({{ _id: 1, n: 0 }})"),
        )
        .await;
    }
    let script =
        format!("db.getCollection(\"{a}\").find({{}})\ndb.getCollection(\"{b}\").find({{}})");
    let out = run(&mut s, &script).await;
    assert_eq!(out.results.len(), 2);
    let second = script.find(&format!("db.getCollection(\"{b}\")")).unwrap();
    assert_eq!(
        (out.results[0].offset, out.results[1].offset),
        (Some(0), Some(second))
    );
    // The collection of the statement at the result's place, as the grid
    // reads it (gridEdit.resultStatement): `b`'s, not the script's first.
    let at = out.results[1].offset.unwrap();
    let target = [a, b]
        .into_iter()
        .find(|n| script[at..].starts_with(&format!("db.getCollection(\"{n}\").find(")))
        .unwrap();
    assert_eq!(target, b);
    let up = d
        .update_script(
            &coll(target),
            &[RowChange {
                key: vec![("_id".into(), json!(1))],
                set: vec![("n".into(), json!(1))],
                ..Default::default()
            }],
        )
        .unwrap();
    run(&mut s, &up).await;
    let n = |name: &str| format!("db.getCollection(\"{name}\").countDocuments({{ _id: 1, n: 1 }})");
    assert_eq!(run(&mut s, &n(a)).await.results[0].rows[0][0], json!(0));
    assert_eq!(run(&mut s, &n(b)).await.results[0].rows[0][0], json!(1));
    for name in [a, b] {
        let _ = run(&mut s, &format!("db.getCollection(\"{name}\").drop()")).await;
    }
}
