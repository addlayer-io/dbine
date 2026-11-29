//! Against an `ahnlich-db` with authentication, which requires TLS. Reads
//! `DBINE_TEST_AHNLICH_KEY_URL` (its host:port) and
//! `DBINE_TEST_AHNLICH_KEY_CA` (its self-signed certificate, the CA to
//! trust). The server has user `ana` with the key `dbine-test-key-123456`;
//! the test makes no stores.
//!
//! ```sh
//! # server.crt / server.key: a self-signed certificate for localhost and
//! # 127.0.0.1 (basicConstraints CA:FALSE, serverAuth); auth.toml:
//! #   [users]
//! #   ana = "<sha256 hex of dbine-test-key-123456>"
//! #   [security]
//! #   min_key_length = 16
//! docker run -d --name dbine-test-ahnlich-key --platform linux/amd64 \
//!   -p 127.0.0.1:25085:1369 -v "$PWD:/certs:ro" ghcr.io/deven96/ahnlich-db:latest \
//!   "ahnlich-db run --host 0.0.0.0 --port 1369 --enable-auth --auth-config /certs/auth.toml --tls-cert /certs/server.crt --tls-key /certs/server.key"
//! DBINE_TEST_AHNLICH_KEY_URL=127.0.0.1:25085 DBINE_TEST_AHNLICH_KEY_CA=$PWD/server.crt \
//!   cargo test -p dbine-driver-ahnlich --test auth -- --ignored
//! ```

use dbine_driver::{ConnectionConfig, Error, QueryOutcome, Session};

fn cfg(url: &str, ca: Option<&str>, user: Option<&str>, key: &str, tls: bool) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: url.into(),
        username: user.map(str::to_string),
        password: Some(key.into()),
        ..Default::default()
    };
    c.options.insert("tls".into(), tls.to_string());
    if let Some(ca) = ca {
        c.options.insert("ca_cert".into(), ca.into());
    }
    c
}

async fn connect(c: &ConnectionConfig) -> Result<Box<dyn Session>, Error> {
    dbine_driver_ahnlich::drivers()[0].connect(c, None).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn a_user_and_its_key_over_tls() {
    let (Ok(url), Ok(ca)) = (
        std::env::var("DBINE_TEST_AHNLICH_KEY_URL"),
        std::env::var("DBINE_TEST_AHNLICH_KEY_CA"),
    ) else {
        eprintln!("DBINE_TEST_AHNLICH_KEY_URL / _CA not set; skipping");
        return;
    };
    // The right user and key, the server's certificate trusted.
    let mut s = connect(&cfg(
        &url,
        Some(&ca),
        Some("ana"),
        "dbine-test-key-123456",
        true,
    ))
    .await
    .expect("connect with the key");
    assert!(s.server_version().await.unwrap().starts_with("Ahnlich DB "));
    let mut out = QueryOutcome::default();
    s.execute("LISTSTORES; PING", 10, &mut out).await.unwrap();
    assert_eq!(out.results.len(), 1);
    // The health check and the properties say it asks for a user.
    let checks = s.health_checks("default").await.unwrap();
    let auth = checks.iter().find(|c| c.id == "auth").expect("auth check");
    assert_eq!(
        auth.severity,
        dbine_driver::health::Severity::Ok,
        "{auth:?}"
    );
    let p = s.database_properties("default").await.unwrap();
    assert!(p
        .info
        .iter()
        .any(|i| i.label == "Autenticación" && i.value.starts_with("sí")));
    // The monitor over TLS: the memory and this client.
    let m = s.monitor().await.unwrap();
    assert!(m
        .metrics
        .iter()
        .any(|x| x.key == "clients" && x.value >= Some(1.0)));
    // A wrong key, no user: refused as authentication.
    for c in [
        cfg(&url, Some(&ca), Some("ana"), "not-the-right-key-000", true),
        cfg(&url, Some(&ca), None, "", true),
        cfg(&url, Some(&ca), Some("luis"), "dbine-test-key-123456", true),
    ] {
        match connect(&c).await {
            Err(Error::AuthFailed(_)) => {}
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("connected without the right key"),
        }
    }
    // Without the CA the certificate isn't trusted; without TLS the
    // server doesn't answer.
    assert!(
        connect(&cfg(&url, None, Some("ana"), "dbine-test-key-123456", true))
            .await
            .is_err()
    );
    assert!(connect(&cfg(
        &url,
        Some(&ca),
        Some("ana"),
        "dbine-test-key-123456",
        false
    ))
    .await
    .is_err());
    // A CA file that isn't there says so.
    match connect(&cfg(
        &url,
        Some("/nonexistent/ca.pem"),
        Some("ana"),
        "dbine-test-key-123456",
        true,
    ))
    .await
    {
        Err(e) => assert!(e.to_string().contains("/nonexistent/ca.pem"), "{e}"),
        Ok(_) => panic!("connected with a missing CA"),
    }
}
