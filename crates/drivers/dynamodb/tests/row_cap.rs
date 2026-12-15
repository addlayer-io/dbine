//! The display cap against DynamoDB Local: a `SELECT` past the cap stops
//! paging there with a total marked as not exact ("5.000+"), never counted
//! on its own; the count on click (`max_rows` 0) is a `Scan` with
//! `Select=COUNT` for a whole table and the statement's own pages
//! otherwise, equal to the real number. Deletes its table at the end.
//!
//! ```sh
//! DBINE_TEST_DYNAMODB_URL=http://localhost:25300 \
//!   cargo test -p dbine-driver-dynamodb --test row_cap -- --ignored --nocapture
//! ```

use aws_sdk_dynamodb::types::*;
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use std::time::Instant;

const TABLE: &str = "rowcap_nonsql_dynamodb";
const ROWS: i64 = 60_000;
const CAP: usize = 5_000;

async fn run(s: &mut Box<dyn Session>, text: &str, max_rows: usize) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(text, max_rows, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{text}: {e}"));
    out
}

/// Deletes the table however the test ends.
struct Cleanup(aws_sdk_dynamodb::Client);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let c = self.0.clone();
        let _ = std::thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(async { c.delete_table().table_name(TABLE).send().await.is_ok() })
        })
        .join();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn selects_stop_at_the_cap_and_count_on_click() {
    let Ok(url) = std::env::var("DBINE_TEST_DYNAMODB_URL") else {
        return;
    };
    let conf = aws_config::defaults(aws_config::BehaviorVersion::latest())
        .region(aws_config::Region::new("us-east-1"))
        .endpoint_url(&url)
        .credentials_provider(aws_credential_types::Credentials::new(
            "dummy", "dummy", None, None, "t",
        ))
        .load()
        .await;
    let client = aws_sdk_dynamodb::Client::new(&conf);
    let _ = client.delete_table().table_name(TABLE).send().await;
    let _cleanup = Cleanup(client.clone());
    client
        .create_table()
        .table_name(TABLE)
        .billing_mode(BillingMode::PayPerRequest)
        .attribute_definitions(
            AttributeDefinition::builder()
                .attribute_name("id")
                .attribute_type(ScalarAttributeType::N)
                .build()
                .unwrap(),
        )
        .key_schema(
            KeySchemaElement::builder()
                .attribute_name("id")
                .key_type(KeyType::Hash)
                .build()
                .unwrap(),
        )
        .send()
        .await
        .unwrap();
    let started = Instant::now();
    let batches: Vec<Vec<WriteRequest>> = (0..ROWS)
        .map(|i| {
            let item = [
                ("id".to_string(), AttributeValue::N(i.to_string())),
                ("g".to_string(), AttributeValue::N((i % 10).to_string())),
                ("s".to_string(), AttributeValue::S(format!("row {i}"))),
            ]
            .into_iter()
            .collect();
            WriteRequest::builder()
                .put_request(PutRequest::builder().set_item(Some(item)).build().unwrap())
                .build()
        })
        .collect::<Vec<_>>()
        .chunks(25)
        .map(<[WriteRequest]>::to_vec)
        .collect();
    let writes = futures::stream::iter(batches.into_iter().map(|b| {
        let c = client.clone();
        async move {
            let mut left = Some([(TABLE.to_string(), b)].into_iter().collect());
            while let Some(items) =
                left.take()
                    .filter(|m: &std::collections::HashMap<_, Vec<_>>| {
                        m.values().any(|v| !v.is_empty())
                    })
            {
                let r = c
                    .batch_write_item()
                    .set_request_items(Some(items))
                    .send()
                    .await
                    .unwrap();
                left = r.unprocessed_items;
            }
        }
    }));
    use futures::StreamExt;
    writes.buffer_unordered(32).collect::<Vec<_>>().await;
    eprintln!("fixture: {ROWS} items in {:?}", started.elapsed());

    let mut cfg = ConnectionConfig {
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
        cfg.options.insert(k.into(), v.into());
    }
    let d = dbine_driver_dynamodb::drivers().pop().unwrap();
    let mut s = d.connect(&cfg, None).await.unwrap();

    let sql = format!(r#"SELECT * FROM "{TABLE}""#);
    let t = Instant::now();
    let capped = run(&mut s, &sql, CAP).await;
    let to_grid = t.elapsed();
    let r = &capped.results[0];
    assert_eq!(r.rows.len(), CAP);
    assert_eq!(
        (r.total_rows, r.truncated, r.total_exact),
        (CAP as u64, true, false)
    );
    // A Scan's order is stable: the same items a larger cap gives first.
    let wider = run(&mut s, &sql, CAP + 10).await;
    assert_eq!(r.rows[..], wider.results[0].rows[..CAP]);
    let one = run(
        &mut s,
        &format!(r#"SELECT * FROM "{TABLE}" WHERE id = 7"#),
        CAP,
    )
    .await;
    assert_eq!(
        (one.results[0].total_rows, one.results[0].total_exact),
        (1, true)
    );

    for (text, real) in [
        (sql.clone(), ROWS as u64),
        (
            format!(r#"SELECT id FROM "{TABLE}" WHERE g = 3"#),
            (ROWS / 10) as u64,
        ),
    ] {
        let t = Instant::now();
        let out = run(&mut s, &text, 0).await;
        let r = &out.results[0];
        eprintln!("count {text}: {} in {:?}", r.total_rows, t.elapsed());
        assert!(r.rows.is_empty() && r.total_exact, "{text}");
        assert_eq!(r.total_rows, real, "{text}");
    }
    eprintln!("time to grid (cap {CAP}): {to_grid:?}");
}
