//! Enum values for the cell editor (`ColumnDef::enum_values`) from a
//! collection's `$jsonSchema` validator, against a real server. MongoDB
//! declares no references, so it has no foreign-key list. Reads
//! `DBINE_TEST_MONGODB_URL` and is skipped without it:
//!
//! ```sh
//! DBINE_TEST_MONGODB_URL='mongodb://root:secret@localhost:25201/?authSource=admin' \
//!   cargo test -p dbine-driver-mongodb --test lookup -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, QueryOutcome};

const DROP: &str = "db.getCollection(\"dbine_enum_t\").drop()";

#[tokio::test]
#[ignore]
async fn validator_enums_carry_their_values() {
    let Ok(url) = std::env::var("DBINE_TEST_MONGODB_URL") else {
        eprintln!("DBINE_TEST_MONGODB_URL not set; skipping");
        return;
    };
    let d = &dbine_driver_mongodb::drivers()[0];
    let mut c = ConnectionConfig {
        driver: d.info().id.into(),
        database: "dbine_it".into(),
        ..Default::default()
    };
    c.options.insert("connection_string".into(), url);
    let mut s = d.connect(&c, None).await.expect("connect");
    let _ = s.execute(DROP, 10, &mut QueryOutcome::default()).await;
    let mut out = QueryOutcome::default();
    let created = s
        .execute(
            r#"db.createCollection("dbine_enum_t", { validator: { $jsonSchema: { bsonType: "object", properties: {
                 estado: { bsonType: "string", enum: ["nuevo", "it's", "a\"b;c\\d"] },
                 n: { enum: [1, 2] }
               } } } })"#,
            10,
            &mut out,
        )
        .await;
    let tables = s.database_schema().await;
    let _ = s.execute(DROP, 10, &mut QueryOutcome::default()).await;
    created.expect("createCollection");
    assert!(out.error.is_none(), "{:?}", out.error);
    let tables = tables.expect("database_schema");
    let t = tables
        .iter()
        .find(|t| t.name == "dbine_enum_t")
        .expect("dbine_enum_t");
    let col = |n: &str| t.columns.iter().find(|c| c.name == n).unwrap();
    assert_eq!(
        col("estado").enum_values,
        Some(vec!["nuevo".into(), "it's".into(), "a\"b;c\\d".into()])
    );
    assert_eq!(col("n").enum_values, None);
}
