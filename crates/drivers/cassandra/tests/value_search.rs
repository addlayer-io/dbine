//! Value search ("Buscar en la base" › Datos) on a real Cassandra, through
//! the grid's own filters (`value_search::by_filter`): CQL filters equality
//! on the server; "contains" needs a SASI or SAI index, and without one the
//! driver says so. Reads `DBINE_TEST_CASSANDRA_URL` and is skipped without it:
//!
//! ```sh
//! docker run -d --name dbine-test-cassandra -p 25402:9042 cassandra:5
//! DBINE_TEST_CASSANDRA_URL=localhost:25402 \
//!   cargo test -p dbine-driver-cassandra --test value_search -- --ignored
//! ```

use dbine_driver::value_search::{by_filter, candidates, ValueKind, ValueMatch, ValueSearch};
use dbine_driver::{ConnectionConfig, Error, ObjectRef, QueryOutcome, Session};

fn cfg(url: &str) -> ConnectionConfig {
    let (host, port) = url.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: "cassandra".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        ..Default::default()
    }
}

async fn exec(s: &mut Box<dyn Session>, sql: &str) -> Result<QueryOutcome, String> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .map_err(|e| format!("{sql}: {e}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{sql}: {e}")),
        None => Ok(out),
    }
}

fn unique(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{prefix}_{}_{nanos}", std::process::id())
}

#[tokio::test]
#[ignore]
async fn by_filter_runs_through_the_grid_filters() {
    let Ok(url) = std::env::var("DBINE_TEST_CASSANDRA_URL") else {
        return;
    };
    let d = dbine_driver_cassandra::drivers()
        .into_iter()
        .find(|d| d.info().id == "cassandra")
        .unwrap();
    let mut s = d.connect(&cfg(&url), None).await.unwrap();
    let ks = unique("dbine_vs");
    let result = async {
        exec(
            &mut s,
            &format!(
                "CREATE KEYSPACE {ks} WITH replication = {{'class': 'SimpleStrategy', 'replication_factor': 1}}"
            ),
        )
        .await?;
        exec(
            &mut s,
            &format!("CREATE TABLE {ks}.t (id int PRIMARY KEY, name text, qty int)"),
        )
        .await?;
        for (id, name, qty) in [(1, "Acme Corp", 1420), (2, "O'Brien \\ \"x\"; --", 7), (4, "ACME corp", 9)] {
            exec(
                &mut s,
                &format!(
                    "INSERT INTO {ks}.t (id, name, qty) VALUES ({id}, '{}', {qty})",
                    name.replace('\'', "''")
                ),
            )
            .await?;
        }
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some(ks.clone()),
            name: "t".into(),
        };
        let cols = s.columns(&t).await.map_err(|e| e.to_string())?;
        let search = |value: &str, mode: ValueMatch| ValueSearch {
            table: Some(t.clone()),
            columns: candidates(
                cols.iter().map(|c| (c.name.as_str(), c.data_type.as_str())),
                value,
                mode,
                &[ValueKind::Text, ValueKind::Number],
            ),
            key_columns: vec!["id".into()],
            value: value.into(),
            mode,
            ..Default::default()
        };
        let ids = |r: &dbine_driver::ValueSearchReport| -> Vec<(String, String)> {
            r.hits
                .iter()
                .map(|h| (h.key[0].value.to_string(), h.column.clone()))
                .collect()
        };
        // Equality on the server, the value as CQL's literal.
        let r = by_filter::run(s.as_mut(), d.as_ref(), &search("Acme Corp", ValueMatch::Exact))
            .await
            .map_err(|e| e.to_string())?;
        if ids(&r) != [("1".to_string(), "name".to_string())] {
            return Err(format!("exact: {:?}", ids(&r)));
        }
        let hostile = "O'Brien \\ \"x\"; --";
        let r = by_filter::run(s.as_mut(), d.as_ref(), &search(hostile, ValueMatch::Exact))
            .await
            .map_err(|e| e.to_string())?;
        if ids(&r) != [("2".to_string(), "name".to_string())] {
            return Err(format!("hostile: {:?}", ids(&r)));
        }
        let r = by_filter::run(s.as_mut(), d.as_ref(), &search("1420", ValueMatch::Exact))
            .await
            .map_err(|e| e.to_string())?;
        if ids(&r) != [("1".to_string(), "qty".to_string())] {
            return Err(format!("number: {:?}", ids(&r)));
        }
        // No LIKE without an index: the driver's own reason.
        match by_filter::run(s.as_mut(), d.as_ref(), &search("acme", ValueMatch::Contains)).await {
            Err(Error::Unsupported(m)) if m.contains("SASI") => Ok(()),
            other => Err(format!("contains: {other:?}")),
        }
    }
    .await;
    let _ = exec(&mut s, &format!("DROP KEYSPACE IF EXISTS {ks}")).await;
    result.unwrap();
}
