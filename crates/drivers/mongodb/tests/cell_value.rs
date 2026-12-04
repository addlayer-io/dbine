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
