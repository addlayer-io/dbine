//! The value viewer's read of one cell (`Session::cell_value`) on
//! DynamoDB, against DynamoDB Local: a binary (B) attribute and a long
//! string read whole up to the viewer's limit and cut past it, by the
//! item's key (one with quotes and a backslash), and a missing item. The
//! statement it writes is tested in `ddl.rs`.
//!
//! ```sh
//! docker run -d --name dbine-test-dynamodb -p 25300:8000 amazon/dynamodb-local -jar DynamoDBLocal.jar -inMemory
//! DBINE_TEST_DYNAMODB_URL=http://localhost:25300 cargo test -p dbine-driver-dynamodb --test cell_value -- --ignored
//! ```

use dbine_driver::{CellRequest, ConnectionConfig, ObjectRef};
use serde_json::{json, Value};

#[test]
fn reads_cells_but_writes_no_bytes() {
    let d = dbine_driver_dynamodb::drivers().pop().unwrap();
    assert!(d.supports_cell_value() && !d.writes_binary_hex());
}

#[tokio::test]
#[ignore]
async fn cell_value_reads_whole_and_cut() {
    let Ok(url) = std::env::var("DBINE_TEST_DYNAMODB_URL") else {
        eprintln!("DBINE_TEST_DYNAMODB_URL not set; skipping");
        return;
    };
    let conf = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_config::Region::new("us-east-1"))
        .endpoint_url(url.clone())
        .credentials_provider(aws_credential_types::Credentials::new(
            "dummy", "dummy", None, None, "t",
        ))
        .load()
        .await;
    let client = aws_sdk_dynamodb::Client::new(&conf);
    use aws_sdk_dynamodb::types::*;
    let _ = client.delete_table().table_name("dbine_cv").send().await;
    client
        .create_table()
        .table_name("dbine_cv")
        .billing_mode(BillingMode::PayPerRequest)
        .attribute_definitions(
            AttributeDefinition::builder()
                .attribute_name("k")
                .attribute_type(ScalarAttributeType::S)
                .build()
                .unwrap(),
        )
        .key_schema(
            KeySchemaElement::builder()
                .attribute_name("k")
                .key_type(KeyType::Hash)
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let bytes: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    let text = format!("{}ñ", "x".repeat(70_000));
    let key = "a'b\"c\\d;e`]";
    client
        .put_item()
        .table_name("dbine_cv")
        .item("k", AttributeValue::S(key.into()))
        .item("b", AttributeValue::B(bytes.into()))
        .item("t", AttributeValue::S(text.clone()))
        .send()
        .await
        .unwrap();

    let mut c = ConnectionConfig {
        driver: "dynamodb".into(),
        ..Default::default()
    };
    for (k, v) in [
        ("region", "us-east-1"),
        ("auth_mode", "keys"),
        ("access_key_id", "dummy"),
        ("secret_access_key", "dummy"),
        ("endpoint_url", url.as_str()),
    ] {
        c.options.insert(k.into(), v.into());
    }
    let d = dbine_driver_dynamodb::drivers().pop().unwrap();
    let mut s = d.connect(&c, None).await.unwrap();
    let req = |k: &str, column: &str, max_bytes: u64| CellRequest {
        table: ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "dbine_cv".into(),
        },
        key: vec![("k".into(), json!(k))],
        column: column.into(),
        types: vec![],
        max_bytes,
    };
    let v = s.cell_value(&req(key, "b", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{hex}")));
    assert!(v.found && !v.truncated);
    let v = s.cell_value(&req(key, "b", 100)).await.unwrap();
    assert_eq!(v.value, Value::String(format!("0x{}…", &hex[..200])));
    assert!(v.truncated);
    let v = s.cell_value(&req(key, "t", 1 << 20)).await.unwrap();
    assert_eq!(v.value, Value::String(text.clone()));
    let v = s.cell_value(&req(key, "t", 10)).await.unwrap();
    assert_eq!((v.value, v.truncated), (json!("xxxxxxxxxx"), true));
    assert!(
        !s.cell_value(&req("no está", "b", 1 << 20))
            .await
            .unwrap()
            .found
    );

    let _ = client.delete_table().table_name("dbine_cv").send().await;
}
