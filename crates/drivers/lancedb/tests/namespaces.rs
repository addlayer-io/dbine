//! LanceDB namespaces as the explorer's databases: the root of the folder is
//! «default», each namespace below it is a database named by its path
//! (`sales`, `sales/eu`), and a session on one sees, makes and drops only
//! its own tables. Each test works in its own temp dir.

use dbine_driver::{ConnectionConfig, Error, ObjectRef, QueryOutcome, Session};

fn cfg(dir: &std::path::Path) -> ConnectionConfig {
    ConnectionConfig {
        driver: "lancedb".into(),
        host: dir.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

async fn connect(c: &ConnectionConfig, database: Option<&str>) -> Result<Box<dyn Session>, Error> {
    dbine_driver_lancedb::drivers()[0]
        .connect(c, database)
        .await
}

async fn run(s: &mut Box<dyn Session>, text: &str) -> Result<QueryOutcome, Error> {
    let mut out = QueryOutcome::default();
    s.execute(text, 1000, &mut out).await.map(|_| out)
}

async fn names(s: &mut Box<dyn Session>) -> Vec<String> {
    s.list_objects()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.name)
        .collect()
}

#[test]
fn the_level_below_the_connection_is_namespaces() {
    let d = &dbine_driver_lancedb::drivers()[0];
    assert_eq!(d.info().databases_label, "Namespaces");
    let caps = d.capabilities();
    assert!(caps.create_database && caps.drop_database);
}

#[tokio::test]
async fn namespaces_are_databases_with_their_own_tables() {
    let dir = tempfile::tempdir().unwrap();
    let c = cfg(dir.path());
    let mut root = connect(&c, None).await.unwrap();
    assert_eq!(root.list_databases().await.unwrap(), ["default"]);
    run(&mut root, "CREATE TABLE top (id BIGINT)")
        .await
        .unwrap();

    root.create_database("sales").await.unwrap();
    root.create_database("sales/eu").await.unwrap();
    root.create_database("hr").await.unwrap();
    assert_eq!(
        root.list_databases().await.unwrap(),
        ["default", "hr", "sales", "sales/eu"]
    );
    // A name LanceDB doesn't take, or a parent that isn't there.
    assert!(root.create_database("bad name").await.is_err());
    assert!(root.create_database("nope/child").await.is_err());
    assert!(root.create_database("sales").await.is_err());

    let mut sales = connect(&c, Some("sales")).await.unwrap();
    assert!(names(&mut sales).await.is_empty());
    run(
        &mut sales,
        "CREATE TABLE orders (id BIGINT NOT NULL, total DOUBLE, PRIMARY KEY (id))",
    )
    .await
    .unwrap();
    run(&mut sales, "INSERT INTO orders VALUES (1, 9.5), (2, 20.0)")
        .await
        .unwrap();
    let out = run(&mut sales, "SELECT sum(total) AS s FROM orders")
        .await
        .unwrap();
    assert_eq!(out.results[0].rows[0][0], serde_json::json!(29.5));
    assert_eq!(names(&mut sales).await, ["orders"]);
    let cols = sales
        .columns(&ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "orders".into(),
        })
        .await
        .unwrap();
    assert_eq!(cols.len(), 2);
    // Each level sees only its own tables.
    assert_eq!(names(&mut root).await, ["top"]);
    let mut eu = connect(&c, Some("sales/eu")).await.unwrap();
    run(&mut eu, "CREATE TABLE orders (id BIGINT)")
        .await
        .unwrap();
    run(&mut eu, "INSERT INTO orders VALUES (7)").await.unwrap();
    let out = run(&mut eu, "SELECT count(*) FROM orders").await.unwrap();
    assert_eq!(out.results[0].rows[0][0], serde_json::json!(1));
    let out = run(&mut sales, "SELECT count(*) FROM orders")
        .await
        .unwrap();
    assert_eq!(out.results[0].rows[0][0], serde_json::json!(2));
    // «default» is the root.
    let mut again = connect(&c, Some("default")).await.unwrap();
    assert_eq!(names(&mut again).await, ["top"]);
    // A copy and a drop stay in the namespace; LanceDB clones only in the
    // root of a folder.
    let e = run(&mut sales, "CREATE TABLE copy CLONE orders")
        .await
        .unwrap_err();
    assert!(
        matches!(&e, Error::Unsupported(m) if m.contains("raíz")),
        "{e:?}"
    );
    run(&mut sales, "CREATE TABLE copy AS SELECT * FROM orders")
        .await
        .unwrap();
    assert_eq!(names(&mut sales).await, ["copy", "orders"]);
    run(&mut sales, "DROP TABLE copy").await.unwrap();
    assert_eq!(names(&mut sales).await, ["orders"]);
    // A namespace that isn't there.
    assert!(connect(&c, Some("missing")).await.is_err());

    // Dropping a namespace drops its tables and the namespaces below it.
    root.drop_database("sales").await.unwrap();
    assert_eq!(root.list_databases().await.unwrap(), ["default", "hr"]);
    assert!(connect(&c, Some("sales")).await.is_err());
    // The root can't be dropped.
    let e = root.drop_database("default").await.unwrap_err();
    assert!(matches!(e, Error::Unsupported(_)), "{e:?}");
    assert_eq!(names(&mut root).await, ["top"]);
}

#[tokio::test]
async fn a_read_only_connection_makes_no_namespaces() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(dir.path());
    let mut w = connect(&c, None).await.unwrap();
    w.create_database("ns").await.unwrap();
    c.read_only = true;
    let mut ro = connect(&c, None).await.unwrap();
    assert!(ro.create_database("other").await.is_err());
    assert!(ro.drop_database("ns").await.is_err());
    assert_eq!(ro.list_databases().await.unwrap(), ["default", "ns"]);
}
