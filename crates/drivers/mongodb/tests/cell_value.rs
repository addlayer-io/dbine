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

/// The grid's own key for a row: its `_id` cell, as the web sends it (the
/// document, parsed from the cell's text, where the result types the
/// column `object`; the text otherwise).
fn grid_key(r: &dbine_driver::StatementResult, row: usize) -> Value {
    let at = r.columns.iter().position(|c| c.name == "_id").unwrap();
    let cell = r.rows[row][at].clone();
    let types: Vec<&str> = r.columns[at].type_name.split('|').collect();
    match cell.as_str() {
        Some(t) if t.starts_with('{') && types == ["object"] => serde_json::from_str(t).unwrap(),
        _ => cell,
    }
}

/// A compound `_id` against a real server: the browse types the column
/// and writes each `_id` exactly (an ObjectId, a date and a long past 2^53
/// in Extended JSON); the grid's key, the document, reads a cut value
/// whole, edits a field and deletes the row, each touching only that
/// document: not the one whose `_id` has the same fields in another order,
/// nor the one whose `_id` is a string that reads like a document. And a
/// file loaded as bytes into a field typed as text is a BinData, an empty
/// one too.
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

    // Only the documents: the column is `object`, each `_id` exact.
    let out = run(
        &mut s,
        &format!("db.getCollection(\"{name}\").find({{ _id: {{ $type: \"object\" }} }})"),
    )
    .await;
    let r = &out.results[0];
    assert_eq!(r.columns[0].type_name, "object");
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
    // All of them: the column also holds a string, which may read the same.
    let out = run(&mut s, &format!("db.getCollection(\"{name}\").find({{}})")).await;
    assert_eq!(out.results[0].columns[0].type_name, "object|string");

    let req = |id: &Value, field: &str, max_bytes: u64| CellRequest {
        table: target.clone(),
        key: vec![("_id".into(), id.clone())],
        column: field.into(),
        types: vec![],
        max_bytes,
    };
    let text_id = json!("{\"a\":1}");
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
    let types = out.results[0].columns.clone();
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
