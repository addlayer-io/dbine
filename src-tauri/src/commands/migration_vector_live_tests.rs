//! Vectors through the migration's own code (`plan` and `run_migration`, what "Migrar" runs:
//! the conversion with the target's capabilities, the target driver's DDL, the transfer engine
//! with the jobs the migration builds) against live servers:
//!
//! - pgvector: `dbine-test-pgvector` (`DBINE_TEST_PGVECTOR_URL`, default
//!   `postgres://postgres:pw@127.0.0.1:27200`);
//! - libSQL: `dbine-test-libsql` (`DBINE_TEST_LIBSQL_URL`, default `http://127.0.0.1:25880`);
//! - MongoDB Atlas Local: `dbine-test-atlas` (`DBINE_TEST_ATLAS_URL`, default
//!   `mongodb://127.0.0.1:27205/?directConnection=true`);
//! - CockroachDB: `dbine-test-cockroach` (`DBINE_TEST_COCKROACH_URL`, default
//!   `postgres://root@127.0.0.1:26014/defaultdb`), optional;
//! - CrateDB: `dbine-test-cratedb` (`DBINE_TEST_CRATEDB_URL`, default
//!   `postgres://crate@127.0.0.1:25021/doc`);
//! - Qdrant: `dbine-test-qdrant` (`DBINE_TEST_QDRANT_URL`, default `http://127.0.0.1:25061`);
//! - Milvus: `dbine-test-milvus` (`DBINE_TEST_MILVUS_URL`, default `http://127.0.0.1:25065`);
//! - Ahnlich: `dbine-test-ahnlich` (`DBINE_TEST_AHNLICH_URL`, default `127.0.0.1:25080`,
//!   without authentication);
//! - Weaviate: `dbine-test-weaviate` (`DBINE_TEST_WEAVIATE_URL`, default
//!   `http://127.0.0.1:25067`, and its gRPC port `DBINE_TEST_WEAVIATE_GRPC_PORT`,
//!   default 25068);
//! - Faiss: no server, a folder of index files under the temp dir, removed at the end;
//! - HelixDB: `dbine-test-helixdb` (`DBINE_TEST_HELIXDB_URL`, default
//!   `http://127.0.0.1:25096`).
//!
//! And a graph's labels as the source, vectors or not: HelixDB's node and edge labels, and the
//! labels and relationship types of
//!
//! - Neo4j: `dbine-test-neo4j` (`DBINE_TEST_NEO4J_URL`, `user:pass@host:port`, default
//!   `neo4j:dbine-test-pass@127.0.0.1:17687`);
//! - Memgraph: `dbine-test-memgraph` (`DBINE_TEST_MEMGRAPH_URL`, default `127.0.0.1:27687`).
//!
//! Ignored by default:
//!
//! ```sh
//! cargo test -p dbine --lib -- --ignored vector_live_migration --test-threads=1 --nocapture
//! cargo test -p dbine --lib -- --ignored labels_and_relationships_into_postgres --nocapture
//! ```
//!
//! Each test drops what it makes before it starts and when it ends, also when a check failed.

use super::*;
use dbine_core::{SavedConnection, StateStore};
use dbine_driver::{ConnectionConfig, QueryOutcome};
use futures_util::FutureExt;
use std::panic::AssertUnwindSafe;

type Res<T> = Result<T, String>;

macro_rules! check {
    ($cond:expr, $($msg:tt)+) => {
        if !$cond {
            return Err(format!($($msg)+));
        }
    };
}

fn env_or(k: &str, default: &str) -> String {
    std::env::var(k)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.into())
}

/// A `postgres://user[:pw]@host:port[/db]` URL as a config of `driver` on `database`.
fn pg_like(driver: &str, url: &str, database: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split(['/', '?']).next().unwrap_or(rest);
    let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "5432"));
    ConnectionConfig {
        driver: driver.into(),
        host: host.into(),
        port: port.parse().unwrap_or(5432),
        username: Some(user.into()),
        password: (!pass.is_empty()).then(|| pass.to_string()),
        database: database.into(),
        ..Default::default()
    }
}

fn pgvector(database: &str) -> ConnectionConfig {
    pg_like(
        "postgres",
        &env_or(
            "DBINE_TEST_PGVECTOR_URL",
            "postgres://postgres:pw@127.0.0.1:27200",
        ),
        database,
    )
}

fn cockroach(database: &str) -> ConnectionConfig {
    pg_like(
        "cockroachdb",
        &env_or(
            "DBINE_TEST_COCKROACH_URL",
            "postgres://root@127.0.0.1:26014/defaultdb",
        ),
        database,
    )
}

fn cratedb() -> ConnectionConfig {
    pg_like(
        "cratedb",
        &env_or(
            "DBINE_TEST_CRATEDB_URL",
            "postgres://crate@127.0.0.1:25021/doc",
        ),
        "doc",
    )
}

fn libsql() -> ConnectionConfig {
    ConnectionConfig {
        driver: "libsql".into(),
        host: env_or("DBINE_TEST_LIBSQL_URL", "http://127.0.0.1:25880"),
        ..Default::default()
    }
}

fn atlas(database: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "mongodb".into(),
        database: database.into(),
        ..Default::default()
    };
    c.options.insert(
        "connection_string".into(),
        env_or(
            "DBINE_TEST_ATLAS_URL",
            "mongodb://127.0.0.1:27205/?directConnection=true",
        ),
    );
    c
}

async fn open(cfg: &ConnectionConfig) -> Res<Box<dyn Session>> {
    let d = dbine_drivers::find(&cfg.driver).ok_or(format!("no driver {}", cfg.driver))?;
    let db = (!cfg.database.is_empty()).then_some(cfg.database.as_str());
    d.connect(cfg, db)
        .await
        .map_err(|e| format!("connect {}: {e}", cfg.driver))
}

async fn sql(cfg: &ConnectionConfig, text: &str) -> Res<QueryOutcome> {
    let mut s = open(cfg).await?;
    let mut out = QueryOutcome::default();
    s.execute(text, 100_000, &mut out)
        .await
        .map_err(|e| format!("{e}\n--- {text}"))?;
    match out.error.take() {
        Some(e) => Err(format!("{e}\n--- {text}")),
        None => Ok(out),
    }
}

/// The last result's rows.
async fn rows(cfg: &ConnectionConfig, text: &str) -> Res<Vec<Vec<Value>>> {
    Ok(sql(cfg, text)
        .await?
        .results
        .into_iter()
        .rev()
        .find(|r| !r.columns.is_empty())
        .map(|r| r.rows)
        .unwrap_or_default())
}

fn int(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or(-1)
}

/// A binary vector, as a result gives it (a JSON array or its text, of 0 / 1 or of libSQL's
/// 1 / -1), as its bit string.
fn bits(v: &Value) -> Option<String> {
    let n = match v {
        Value::String(s) => dbine_driver::vector::parse(s)?,
        other => dbine_driver::vector::parse_value(other)?,
    };
    Some(
        n.into_iter()
            .map(|x| if x > 0.0 { '1' } else { '0' })
            .collect(),
    )
}

/// A state of its own, in its own folder (removed at the end), with `conns` saved.
struct Env {
    state: AppState,
    runs: MigrationRuns,
    dir: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn env(tag: &str, conns: &[(&str, &ConnectionConfig)]) -> Env {
    let dir = std::env::temp_dir().join(format!(
        "dbine-migvec-{tag}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let state = AppState::new(StateStore::open(&dir.join("state.sqlite")).unwrap());
    for (id, cfg) in conns {
        let conn = SavedConnection {
            id: id.to_string(),
            name: id.to_string(),
            color: None,
            config: (*cfg).clone(),
            save_password: false,
            folder_id: None,
            tags: vec![],
            mcp_level: None,
            updated_at: String::new(),
        };
        state.store.save_connection(&conn).unwrap();
        state.typed_secrets.insert(
            id.to_string(),
            [(
                "password".to_string(),
                cfg.password.clone().unwrap_or_default(),
            )]
            .into_iter()
            .collect(),
        );
    }
    let runs = MigrationRuns::open(&dir);
    Env { state, runs, dir }
}

fn plan_args(database: &str, table: &str, target_driver: &str) -> PlanArgs {
    PlanArgs {
        connection_id: "src".into(),
        database: database.into(),
        tables: vec![TableRef {
            schema: None,
            name: table.into(),
        }],
        target_driver: target_driver.into(),
        options: PlanOptions {
            fold_case: true,
            target_schema: None,
            drop: false,
            if_exists: true,
            indexes: true,
            foreign_keys: true,
            data: true,
            keep_schemas: true,
        },
        mode: MigrationMode::Convert,
        sync: SyncOptions::default(),
        target: None,
    }
}

/// Runs the migration of `plan` into connection `tgt`; it must end `done`.
async fn migrate(e: &Env, id: &str, plan: PlanArgs, target_database: &str) -> Res<RunResult> {
    let args = RunArgs {
        migration_id: id.into(),
        plan,
        target_connection_id: "tgt".into(),
        target_database: target_database.into(),
        transfer: TransferOptions {
            parallel: Some(2),
            order: None,
            commit_rows: None,
        },
    };
    let r = run_migration(&e.state, &e.runs, args, Arc::new(|_| {}))
        .await
        .map_err(|e| e.to_string())?;
    check!(
        r.status == "done",
        "{id}: {} {:?} {:?}",
        r.status,
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    Ok(r)
}

fn issues_of(p: &MigrationPlan, code: IssueCode) -> Vec<&Issue> {
    p.issues.iter().filter(|i| i.code == code).collect()
}

/// Runs `body`, then `cleanup`, also when `body` failed or panicked; both must succeed.
async fn guarded<B, C>(body: B, cleanup: C)
where
    B: std::future::Future<Output = Res<()>>,
    C: std::future::Future<Output = Res<()>>,
{
    let res = AssertUnwindSafe(body)
        .catch_unwind()
        .await
        .unwrap_or_else(|p| {
            Err(p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "panicked".into()))
        });
    let cleaned = cleanup.await;
    res.unwrap();
    cleaned.expect("clean up at the end");
}

/// A fresh pgvector database `db`, with the extension.
async fn pg_db(db: &str) -> Res<()> {
    pg_db_drop(db).await?;
    sql(&pgvector("postgres"), &format!("CREATE DATABASE {db}")).await?;
    sql(&pgvector(db), "CREATE EXTENSION IF NOT EXISTS vector")
        .await
        .map(|_| ())
}

async fn pg_db_drop(db: &str) -> Res<()> {
    sql(
        &pgvector("postgres"),
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    )
    .await
    .map(|_| ())
}

/// A vector of `n` dimensions, for a libSQL `vector32('…')`.
fn wide(n: usize, seed: usize) -> String {
    let v: Vec<String> = (0..n)
        .map(|i| format!("{}", ((i * 7 + seed) % 13) as f32 / 8.0 - 0.5))
        .collect();
    format!("[{}]", v.join(","))
}

// -- A4: pgvector's dimension limit per target ------------------------------------------------------

const WIDE: &str = "zz_migvec_wide";
const WIDE_DB: &str = "dbine_e2e_migvec_wide";

/// A 3072-dimension vector with a vector index (libSQL's) migrated into PostgreSQL: pgvector's
/// HNSW indexes up to 2000 dimensions of `vector`, so the plan leaves the index out with the
/// reason and still builds, and the run creates the table and copies the rows. Into CockroachDB
/// (its own vector indexes take more), the plan keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-libsql and dbine-test-pgvector (CockroachDB optional)"]
async fn vector_live_migration_leaves_out_a_pgvector_index_past_its_dimensions() {
    let lib = libsql();
    let clean = || async {
        sql(&libsql(), &format!("DROP TABLE IF EXISTS {WIDE}")).await?;
        pg_db_drop(WIDE_DB).await?;
        if open(&cockroach("defaultdb")).await.is_ok() {
            sql(
                &cockroach("defaultdb"),
                &format!("DROP DATABASE IF EXISTS {WIDE_DB} CASCADE"),
            )
            .await?;
        }
        Ok::<(), String>(())
    };
    clean().await.expect("clean up first");
    let body = async {
        sql(
            &lib,
            &format!(
                "CREATE TABLE {WIDE} (id INTEGER PRIMARY KEY, emb F32_BLOB(3072)); \
                 CREATE INDEX {WIDE}_ix ON {WIDE} (libsql_vector_idx(emb, 'metric=cosine')); \
                 INSERT INTO {WIDE} VALUES (1, vector32('{}')), (2, vector32('{}')), (3, NULL)",
                wide(3072, 1),
                wide(3072, 5)
            ),
        )
        .await?;
        pg_db(WIDE_DB).await?;
        let e = env("wide", &[("src", &lib), ("tgt", &pgvector(WIDE_DB))]);

        // The plan: the index is left out, with the reason; the script builds.
        let p = plan(&e.state, &plan_args("", WIDE, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        let dropped = issues_of(&p, IssueCode::IndexDropped);
        println!("postgres: {dropped:?}");
        check!(
            dropped
                .iter()
                .any(|i| i.message.contains("2000") && i.message.contains("3072")),
            "no dimension reason: {:?}",
            p.issues
        );
        check!(p.script.contains("vector(3072)"), "{}", p.script);
        check!(
            !p.script.to_ascii_lowercase().contains("using hnsw"),
            "{}",
            p.script
        );

        // The run: the table and its rows, no index.
        let r = migrate(&e, "wide-pg", plan_args("", WIDE, "postgres"), WIDE_DB).await?;
        println!(
            "postgres run: {:?}",
            r.tables
                .iter()
                .map(|t| (&t.status, t.rows_done))
                .collect::<Vec<_>>()
        );
        let n = rows(
            &pgvector(WIDE_DB),
            &format!("SELECT count(*), count(emb) FROM {WIDE}"),
        )
        .await?;
        check!((int(&n[0][0]), int(&n[0][1])) == (3, 2), "{n:?}");
        let ix = rows(
            &pgvector(WIDE_DB),
            &format!("SELECT indexdef FROM pg_indexes WHERE tablename = '{WIDE}'"),
        )
        .await?;
        check!(
            !ix.iter()
                .any(|r| r[0].as_str().unwrap_or("").contains("hnsw")),
            "{ix:?}"
        );
        let dims = rows(
            &pgvector(WIDE_DB),
            &format!("SELECT vector_dims(emb) FROM {WIDE} WHERE id = 1"),
        )
        .await?;
        check!(int(&dims[0][0]) == 3072, "{dims:?}");

        // Into CockroachDB the index stays.
        let p = plan(&e.state, &plan_args("", WIDE, "cockroachdb"))
            .await
            .map_err(|e| e.to_string())?;
        check!(
            !issues_of(&p, IssueCode::IndexDropped)
                .iter()
                .any(|i| i.object.as_deref() == Some(&format!("{WIDE}_ix"))),
            "CockroachDB: {:?}",
            p.issues
        );
        check!(
            p.script.contains("CREATE VECTOR INDEX"),
            "CockroachDB:\n{}",
            p.script
        );
        if open(&cockroach("defaultdb")).await.is_ok() {
            sql(
                &cockroach("defaultdb"),
                &format!("CREATE DATABASE {WIDE_DB}"),
            )
            .await?;
            let e = env("wide-crdb", &[("src", &lib), ("tgt", &cockroach(WIDE_DB))]);
            let r = migrate(&e, "wide-crdb", plan_args("", WIDE, "cockroachdb"), WIDE_DB).await?;
            println!(
                "cockroachdb run: {:?}",
                r.tables
                    .iter()
                    .map(|t| (&t.status, t.rows_done))
                    .collect::<Vec<_>>()
            );
            let ix = rows(
                &cockroach(WIDE_DB),
                &format!("SELECT index_name FROM [SHOW INDEXES FROM {WIDE}]"),
            )
            .await?;
            println!("cockroachdb indexes: {ix:?}");
            check!(
                ix.iter()
                    .any(|r| r[0].as_str() == Some(&format!("{WIDE}_ix"))),
                "{ix:?}"
            );
        } else {
            println!("NOTE: CockroachDB not reachable: only its plan was checked");
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- A4 notes, C2: what the conversion report says about vector indexes -------------------------------

const BITS: &str = "zz_migvec_bits";
const BITS_DB: &str = "dbine_e2e_migvec_bits";

async fn pg_bits_source() -> Res<()> {
    pg_db(BITS_DB).await?;
    sql(
        &pgvector(BITS_DB),
        &format!(
            "CREATE TABLE {BITS} (id int PRIMARY KEY, emb bit(16)); \
             CREATE INDEX {BITS}_ix ON {BITS} USING hnsw (emb bit_hamming_ops); \
             INSERT INTO {BITS} VALUES (1, B'1000000000000000'), (2, B'1110000000000000'), \
             (3, B'0111111111111111'), (4, B'1100000000000000'), (5, NULL)"
        ),
    )
    .await
    .map(|_| ())
}

/// The bits every target must hold, by id.
fn want_bits() -> Vec<(i64, Option<String>)> {
    vec![
        (1, Some("1000000000000000".into())),
        (2, Some("1110000000000000".into())),
        (3, Some("0111111111111111".into())),
        (4, Some("1100000000000000".into())),
        (5, None),
    ]
}

fn id_bits(rows: Vec<Vec<Value>>) -> Vec<(i64, Option<String>)> {
    let mut out: Vec<_> = rows
        .iter()
        .map(|r| (int(&r[0]), r.get(1).and_then(bits)))
        .collect();
    out.sort_by_key(|r| r.0);
    out
}

/// pgvector's `bit(16)` with a Hamming index: into MongoDB it's searched by euclidean and into
/// libSQL by cosine (both rank bits as Hamming), each said in the plan; libSQL's 1-bit vectors
/// with an L2 index become pgvector's `bit(16)` searched by Hamming, said too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-libsql"]
async fn vector_live_migration_plan_says_how_vector_indexes_change() {
    const LBITS: &str = "zz_migvec_lbits";
    let clean = || async {
        pg_db_drop(BITS_DB).await?;
        sql(&libsql(), &format!("DROP TABLE IF EXISTS {LBITS}"))
            .await
            .map(|_| ())
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_bits_source().await?;
        let e = env("notes", &[("src", &pgvector(BITS_DB))]);
        let changed = |p: &MigrationPlan| {
            issues_of(p, IssueCode::IndexChanged)
                .iter()
                .map(|i| i.message.clone())
                .collect::<Vec<_>>()
        };
        let p = plan(&e.state, &plan_args(BITS_DB, BITS, "mongodb"))
            .await
            .map_err(|e| e.to_string())?;
        println!("mongodb: {:?}", changed(&p));
        check!(
            changed(&p)
                .iter()
                .any(|m| m.contains("hamming") && m.contains("euclidean")),
            "MongoDB: {:?}",
            p.issues
        );
        check!(
            p.script.contains("vector(16, bit)") || p.script.contains("createSearchIndex"),
            "{}",
            p.script
        );
        let p = plan(&e.state, &plan_args(BITS_DB, BITS, "libsql"))
            .await
            .map_err(|e| e.to_string())?;
        println!("libsql: {:?}", changed(&p));
        check!(
            changed(&p)
                .iter()
                .any(|m| m.contains("coseno") && m.contains("Hamming")),
            "libSQL: {:?}",
            p.issues
        );
        check!(
            issues_of(&p, IssueCode::IndexDropped).is_empty(),
            "libSQL: {:?}",
            p.issues
        );
        check!(
            p.script.contains("F1BIT_BLOB(16)") && p.script.contains("metric=cosine"),
            "{}",
            p.script
        );

        // libSQL → pgvector: L2 over 1-bit vectors is Hamming there.
        sql(
            &libsql(),
            &format!(
                "CREATE TABLE {LBITS} (id INTEGER PRIMARY KEY, emb F1BIT_BLOB(16)); \
                 CREATE INDEX {LBITS}_ix ON {LBITS} (libsql_vector_idx(emb, 'metric=l2'))"
            ),
        )
        .await?;
        let e = env("notes-lib", &[("src", &libsql())]);
        let p = plan(&e.state, &plan_args("", LBITS, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres: {:?}", changed(&p));
        check!(
            changed(&p).iter().any(|m| m.contains("l2 queda hamming")),
            "pgvector: {:?}",
            p.issues
        );
        check!(
            p.script.contains("bit(16)") && p.script.contains("bit_hamming_ops"),
            "{}",
            p.script
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- A5 + C1: pgvector's binary vectors migrated into libSQL and MongoDB ------------------------------

/// pgvector's `bit(16)` with a Hamming index migrated into libSQL: an `F1BIT_BLOB(16)` holding
/// the same bits (pgvector reads them as bit strings; the run hands libSQL its binary vectors),
/// with a cosine index that finds the nearest by Hamming.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-libsql"]
async fn vector_live_migration_moves_pgvector_bits_into_libsql() {
    let clean = || async {
        pg_db_drop(BITS_DB).await?;
        sql(&libsql(), &format!("DROP TABLE IF EXISTS {BITS}"))
            .await
            .map(|_| ())
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_bits_source().await?;
        let e = env(
            "bits-lib",
            &[("src", &pgvector(BITS_DB)), ("tgt", &libsql())],
        );
        migrate(&e, "bits-lib", plan_args(BITS_DB, BITS, "libsql"), "").await?;
        let got = id_bits(
            rows(
                &libsql(),
                &format!("SELECT id, CASE WHEN emb IS NULL THEN NULL ELSE vector_extract(emb) END FROM {BITS}"),
            )
            .await?,
        );
        check!(got == want_bits(), "libSQL: {got:?}");
        let ix = rows(
            &libsql(),
            &format!("SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = '{BITS}'"),
        )
        .await?;
        println!("libsql index: {ix:?}");
        check!(
            ix.iter()
                .any(|r| r[0].as_str().unwrap_or("").contains("metric=cosine")),
            "{ix:?}"
        );
        let q = "vector1bit('[1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]')";
        let found = rows(
            &libsql(),
            &format!(
                "SELECT t.id, vector_distance_cos(z.emb, {q}) FROM vector_top_k('{BITS}_ix', {q}, 3) t \
                 JOIN {BITS} z ON z.rowid = t.id"
            ),
        )
        .await?;
        let ids: Vec<i64> = found.iter().map(|r| int(&r[0])).collect();
        check!(ids == [1, 4, 2], "nearest by Hamming: {found:?}");
        Ok(())
    };
    guarded(body, clean()).await;
}

/// The same into MongoDB (Atlas Local): MongoDB describes a new, empty collection by no field,
/// so the run marks the vector from the type the conversion made, and the bits arrive as the
/// vector `vectorSearch` finds (never as the bit string's text).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-atlas"]
async fn vector_live_migration_moves_pgvector_bits_into_atlas() {
    let clean = || async {
        pg_db_drop(BITS_DB).await?;
        sql(&atlas(BITS_DB), "db.dropDatabase()").await.map(|_| ())
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_bits_source().await?;
        let e = env(
            "bits-atlas",
            &[("src", &pgvector(BITS_DB)), ("tgt", &atlas(BITS_DB))],
        );
        migrate(
            &e,
            "bits-atlas",
            plan_args(BITS_DB, BITS, "mongodb"),
            BITS_DB,
        )
        .await?;
        let coll = format!("db.getCollection(\"{BITS}\")");
        let got = id_bits(
            rows(
                &atlas(BITS_DB),
                &format!("{coll}.find({{}}, {{ _id: 0, id: 1, emb: 1 }})"),
            )
            .await?,
        );
        check!(got == want_bits(), "MongoDB: {got:?}");
        let strings = rows(
            &atlas(BITS_DB),
            &format!("{coll}.aggregate([{{ $match: {{ emb: {{ $type: \"string\" }} }} }}, {{ $count: \"n\" }}])"),
        )
        .await?;
        check!(
            strings.is_empty(),
            "bit strings arrived as text: {strings:?}"
        );
        let search = format!(
            "{coll}.aggregate([{{ $vectorSearch: {{ index: \"{BITS}_ix\", path: \"emb\", \
             queryVector: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], numCandidates: 10, limit: 3 }} }}, \
             {{ $project: {{ _id: 0, id: 1 }} }}])"
        );
        let start = Instant::now();
        let found = loop {
            match rows(&atlas(BITS_DB), &search).await {
                Ok(r) if r.len() == 3 => break r,
                _ if start.elapsed() < std::time::Duration::from_secs(120) => {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await
                }
                other => return Err(format!("the vector search never answered: {other:?}")),
            }
        };
        let ids: Vec<i64> = found.iter().map(|r| int(&r[0])).collect();
        check!(ids == [1, 4, 2], "nearest by Hamming: {found:?}");
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- A1 spot check: PostgreSQL into CrateDB -----------------------------------------------------------

const CR_DB: &str = "dbine_e2e_migvec_crate";

/// A parent / child pair with a foreign key and a secondary index migrated from PostgreSQL into
/// CrateDB, which has neither: the plan leaves them out with their reasons and the run creates
/// the tables and copies the rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-cratedb"]
async fn vector_live_migration_into_cratedb_leaves_out_keys_and_indexes() {
    let clean = || async {
        pg_db_drop(CR_DB).await?;
        // The tables keep their source schema (`public`) there.
        for t in [
            "public.zz_migcr_child",
            "public.zz_migcr_parent",
            "doc.zz_migcr_child",
            "doc.zz_migcr_parent",
        ] {
            sql(&cratedb(), &format!("DROP TABLE IF EXISTS {t}")).await?;
        }
        Ok::<(), String>(())
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_db(CR_DB).await?;
        sql(
            &pgvector(CR_DB),
            "CREATE TABLE zz_migcr_parent (id int PRIMARY KEY, name text NOT NULL); \
             CREATE TABLE zz_migcr_child (id int PRIMARY KEY, parent_id int NOT NULL REFERENCES zz_migcr_parent(id), \
             note text, emb vector(3)); \
             CREATE INDEX zz_migcr_child_parent ON zz_migcr_child (parent_id); \
             INSERT INTO zz_migcr_parent VALUES (1, 'a'), (2, 'b'); \
             INSERT INTO zz_migcr_child VALUES (10, 1, 'x', '[1,2,3]'), (11, 2, 'y', NULL), (12, 1, NULL, '[0.5,0,-1]')",
        )
        .await?;
        let e = env("crate", &[("src", &pgvector(CR_DB)), ("tgt", &cratedb())]);
        let mut args = plan_args(CR_DB, "zz_migcr_parent", "cratedb");
        args.tables.push(TableRef {
            schema: None,
            name: "zz_migcr_child".into(),
        });
        let p = plan(&e.state, &args).await.map_err(|e| e.to_string())?;
        let fks = issues_of(&p, IssueCode::ForeignKeyDropped);
        let ixs = issues_of(&p, IssueCode::IndexDropped);
        println!("cratedb fks: {fks:?}\ncratedb indexes: {ixs:?}");
        check!(
            !fks.is_empty() && fks.iter().all(|i| !i.message.is_empty()),
            "{:?}",
            p.issues
        );
        check!(
            ixs.iter()
                .any(|i| i.object.as_deref() == Some("zz_migcr_child_parent")),
            "{:?}",
            p.issues
        );
        check!(
            !p.script.contains("REFERENCES") && !p.script.contains("CREATE INDEX"),
            "{}",
            p.script
        );
        migrate(&e, "crate", args, "doc").await?;
        sql(
            &cratedb(),
            "REFRESH TABLE public.zz_migcr_parent, public.zz_migcr_child",
        )
        .await?;
        let n = rows(&cratedb(), "SELECT count(*) FROM public.zz_migcr_child").await?;
        check!(int(&n[0][0]) == 3, "{n:?}");
        let n = rows(&cratedb(), "SELECT count(*) FROM public.zz_migcr_parent").await?;
        check!(int(&n[0][0]) == 2, "{n:?}");
        let v = rows(
            &cratedb(),
            "SELECT emb FROM public.zz_migcr_child WHERE id = 10",
        )
        .await?;
        println!("cratedb emb: {v:?}");
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Qdrant: a pgvector table into a collection, and back --------------------------------------------

const QD: &str = "zz_migvec_qd";
const QD_DB: &str = "dbine_e2e_migvec_qd";
const QD_BACK_DB: &str = "dbine_e2e_migvec_qdback";
/// The source table's columns.
const QD_COLUMNS: &str = "id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
    created timestamp, meta jsonb, emb vector(4), half halfvec(3), terms sparsevec(10)";

fn qdrant() -> ConnectionConfig {
    ConnectionConfig {
        driver: "qdrant".into(),
        host: env_or("DBINE_TEST_QDRANT_URL", "http://127.0.0.1:25061"),
        ..Default::default()
    }
}

/// The first result of a Qdrant request (the driver's console: `METHOD /path` and a JSON
/// body), each row as its values by column name.
async fn qd_rows(text: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(&qdrant(), text).await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// Drops collection `c` when it's there.
async fn qd_drop(c: &str) -> Res<()> {
    let exists = qd_rows(&format!("GET /collections/{c}/exists")).await?;
    if exists
        .first()
        .and_then(|r| r.get("exists"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        sql(&qdrant(), &format!("DELETE /collections/{c}")).await?;
    }
    Ok(())
}

/// A JSON cell as its value: nested values come as their JSON text.
fn json_cell(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| v.clone()),
        other => other.clone(),
    }
}

/// A sparse vector's `(index from 0, value)` pairs.
type Pairs = Vec<(u64, f64)>;

/// A dense vector, or none.
type Dense = Option<Vec<f64>>;

/// A sparse vector cell as its `(index, value)` pairs, in Qdrant's form
/// (`{"indices": […], "values": […]}`) or pgvector's (`{1:0.5}/10`, positions
/// from 1, given back from 0); with pgvector's dimensions.
fn sparse_pairs(v: &Value) -> Option<(Pairs, Option<u64>)> {
    if let Value::String(s) = v {
        if let Some((body, dims)) = s.trim().rsplit_once('/') {
            let inner = body.trim().strip_prefix('{')?.strip_suffix('}')?;
            let pairs = inner
                .split(',')
                .filter(|p| !p.trim().is_empty())
                .map(|p| {
                    let (i, x) = p.split_once(':')?;
                    Some((i.trim().parse::<u64>().ok()? - 1, x.trim().parse().ok()?))
                })
                .collect::<Option<Vec<_>>>()?;
            return Some((pairs, dims.trim().parse().ok()));
        }
    }
    let v = json_cell(v);
    let at = v.get("indices")?.as_array()?;
    let values = v.get("values")?.as_array()?;
    let pairs = at
        .iter()
        .zip(values)
        .map(|(i, x)| Some((i.as_u64()?, x.as_f64()?)))
        .collect::<Option<Vec<_>>>()?;
    Some((pairs, None))
}

fn dense(v: &Value) -> Option<Vec<f64>> {
    match v {
        Value::String(s) => dbine_driver::vector::parse(s),
        other => dbine_driver::vector::parse_value(other),
    }
}

fn close(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
}

/// The source: every kind of column a pgvector table has, some NULL, an HNSW cosine index
/// (with its `m` and `ef_construction`) on the vector and a plain one on `name` (which
/// becomes Qdrant's only payload index: the other fields have none).
async fn pg_qd_source() -> Res<()> {
    pg_db(QD_DB).await?;
    sql(
        &pgvector(QD_DB),
        &format!(
            "CREATE TABLE {QD} ({QD_COLUMNS}); \
             CREATE INDEX {QD}_emb ON {QD} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {QD}_name ON {QD} (name); \
             INSERT INTO {QD} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]', '{{1:0.5,3:0.25}}/10'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL, '{{10:1}}/10'), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', NULL, '[1,2,3]', NULL), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]', \
              '{{2:-1.5,7:0.75}}/10')"
        ),
    )
    .await
    .map(|_| ())
}

/// Each point's payload, as `pg_qd_source` writes it (a NULL is a key left out).
fn want_payloads() -> Vec<(u64, Value)> {
    use serde_json::json;
    vec![
        (
            1,
            json!({"name": "uno", "price": 12.5, "active": true, "created": "2024-01-31 10:00:00",
                   "meta": {"a": 1, "tags": ["x", "y"]}}),
        ),
        (2, json!({"name": "dos", "active": false})),
        // A timestamp as pgvector's read writes it: microseconds when it has a fraction.
        (
            3,
            json!({"price": 3.0, "created": "2023-06-01 00:00:00.500000", "meta": [1, 2]}),
        ),
        (
            4,
            json!({"name": "cuatro", "price": 0.25, "active": true, "created": "1999-12-31 23:59:59",
                   "meta": {}}),
        ),
    ]
}

/// Each point's vectors: `emb`, `half` and `terms` (indices from 0).
fn want_vectors() -> Vec<(u64, Dense, Dense, Option<Pairs>)> {
    vec![
        (
            1,
            Some(vec![1.0, 0.0, 0.0, 0.0]),
            Some(vec![0.5, 0.25, 1.0]),
            Some(vec![(0, 0.5), (2, 0.25)]),
        ),
        (
            2,
            Some(vec![0.0, 0.6, 0.0, 0.8]),
            None,
            Some(vec![(9, 1.0)]),
        ),
        (3, None, Some(vec![1.0, 2.0, 3.0]), None),
        (
            4,
            Some(vec![0.5, -0.5, 0.5, 0.5]),
            Some(vec![0.0, 0.0, 0.0]),
            Some(vec![(1, -1.5), (6, 0.75)]),
        ),
    ]
}

/// Migrates the source table into Qdrant through the migration's code (no column left out);
/// its plan.
async fn pg_into_qdrant(tag: &str) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(QD_DB)), ("tgt", &qdrant())]);
    let p = plan(&e.state, &plan_args(QD_DB, QD, "qdrant"))
        .await
        .map_err(|e| e.to_string())?;
    println!("qdrant plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(QD_DB, QD, "qdrant"), "").await?;
    println!(
        "qdrant run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// pgvector → Qdrant: the integer key is the point id; every column with a value is in the
/// payload, also those without a payload index; the dense vectors as they were; the sparse
/// vector with its positions from 0 (pgvector's `{1:0.5}` is Qdrant's index 0, as Oracle's
/// sparse text numbers them); the vector's settings from the source's index. Qdrant stores a
/// Cosine vector normalized, which the plan says (`emb`'s are of length 1 here, so they come
/// back equal); the vector without an index gets Euclid, which keeps its values.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-qdrant"]
async fn vector_live_migration_moves_a_pgvector_table_into_qdrant() {
    let clean = || async {
        pg_db_drop(QD_DB).await?;
        qd_drop(QD).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_qd_source().await?;
        let p = pg_into_qdrant("qd").await?;
        check!(
            issues_of(&p, IssueCode::IndexChanged)
                .iter()
                .any(|i| i.object.as_deref() == Some(&format!("{QD}_emb"))
                    && i.message.contains("normalizado")),
            "the plan doesn't say Cosine vectors are stored normalized: {:?}",
            p.issues
        );

        // The collection: its vectors and their settings.
        let info = qd_rows(&format!("GET /collections/{QD}")).await?;
        let info = info.first().ok_or("no collection info")?;
        println!("collection: {info:?}");
        let config = json_cell(info.get("config").ok_or("no config")?);
        let vectors = &config["params"]["vectors"];
        check!(vectors["emb"]["size"] == 4, "emb: {vectors}");
        check!(vectors["emb"]["distance"] == "Cosine", "emb: {vectors}");
        let hnsw = |k: &str| {
            vectors["emb"]["hnsw_config"][k]
                .as_u64()
                .or_else(|| config["hnsw_config"][k].as_u64())
        };
        check!(hnsw("m") == Some(24), "m: {config}");
        check!(hnsw("ef_construct") == Some(80), "ef_construct: {config}");
        check!(vectors["half"]["size"] == 3, "half: {vectors}");
        check!(vectors["half"]["datatype"] == "float16", "half: {vectors}");
        check!(vectors["half"]["distance"] == "Euclid", "half: {vectors}");
        check!(
            config["params"]["sparse_vectors"].get("terms").is_some(),
            "terms: {config}"
        );
        let schema = json_cell(info.get("payload_schema").unwrap_or(&Value::Null));
        println!("payload indexes: {schema}");
        check!(schema["name"]["data_type"] == "keyword", "{schema}");
        check!(
            schema.get("meta").is_none() && schema.get("price").is_none(),
            "{schema}"
        );

        // The points.
        let points = qd_rows(&format!(
            "POST /collections/{QD}/points/scroll\n{{\"limit\": 100, \"with_payload\": true, \"with_vector\": true}}"
        ))
        .await?;
        println!("points: {points:?}");
        let mut ids: Vec<i64> = points
            .iter()
            .map(|p| int(p.get("id").unwrap_or(&Value::Null)))
            .collect();
        ids.sort();
        check!(ids == [1, 2, 3, 4], "point ids: {ids:?}");
        let point = |id: u64| {
            points
                .iter()
                .find(|p| int(p.get("id").unwrap_or(&Value::Null)) == id as i64)
                .expect("point")
        };
        for (id, want) in want_payloads() {
            let p = point(id);
            let got: serde_json::Map<String, Value> = p
                .iter()
                .filter(|(k, v)| {
                    !matches!(k.as_str(), "id" | "emb" | "half" | "terms") && !v.is_null()
                })
                .map(|(k, v)| {
                    let v = if k == "meta" { json_cell(v) } else { v.clone() };
                    (k.clone(), v)
                })
                .collect();
            check!(
                Value::Object(got.clone()) == want,
                "point {id}: payload {got:?}, want {want}"
            );
        }
        for (id, emb, half, terms) in want_vectors() {
            let p = point(id);
            let got = |k: &str| p.get(k).filter(|v| !v.is_null());
            let emb_got = got("emb").and_then(dense);
            check!(
                match (&emb_got, &emb) {
                    (Some(a), Some(b)) => close(a, b),
                    (None, None) => true,
                    _ => false,
                },
                "point {id}: emb {emb_got:?}, want {emb:?}"
            );
            let half_got = got("half").and_then(dense);
            check!(
                match (&half_got, &half) {
                    (Some(a), Some(b)) => close(a, b),
                    (None, None) => true,
                    _ => false,
                },
                "point {id}: half {half_got:?}, want {half:?}"
            );
            let terms_got = got("terms").and_then(sparse_pairs).map(|(p, _)| p);
            check!(
                terms_got == terms,
                "point {id}: terms {terms_got:?}, want {terms:?}"
            );
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

/// The type `table.column` has in pgvector database `db` (`sparsevec(10)`).
async fn pg_type(db: &str, table: &str, column: &str) -> Res<String> {
    let r = rows(
        &pgvector(db),
        &format!(
            "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
             WHERE attrelid = '{table}'::regclass AND attname = '{column}'"
        ),
    )
    .await?;
    r.first()
        .and_then(|r| r.first())
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or(format!("no column {table}.{column} in {db}"))
}

/// Qdrant → pgvector: the collection migrated above goes back into a new database, and the
/// rows, the dense vectors and the sparse ones (positions back from 0 to 1) are the source's.
/// Qdrant keeps no dimension for a sparse vector: the new column takes the one of the highest
/// index in the data (9, from 0: `sparsevec(10)`), so every row has it and pgvector's distances
/// work between them. A table that was already there keeps its own; an empty collection leaves
/// `sparsevec` without one, as the run says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-qdrant"]
async fn vector_live_migration_moves_a_qdrant_collection_back_into_pgvector() {
    let clean = || async {
        pg_db_drop(QD_DB).await?;
        pg_db_drop(QD_BACK_DB).await?;
        qd_drop(QD).await
    };
    clean().await.expect("clean up first");
    let body =
        async {
            pg_qd_source().await?;
            pg_into_qdrant("qd-there").await?;
            pg_db(QD_BACK_DB).await?;
            let e = env(
                "qd-back",
                &[("src", &qdrant()), ("tgt", &pgvector(QD_BACK_DB))],
            );
            let p = plan(&e.state, &plan_args("", QD, "postgres"))
                .await
                .map_err(|e| e.to_string())?;
            println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
            check!(
                p.issues.iter().any(|i| i.object.as_deref() == Some("terms")
                    && i.message.contains("índice más alto")),
                "the plan doesn't say terms takes its dimension from the data: {:?}",
                p.issues
            );
            let r = migrate(&e, "qd-back", plan_args("", QD, "postgres"), QD_BACK_DB).await?;
            println!(
                "postgres run: {:?} {:?}",
                r.tables
                    .iter()
                    .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                    .collect::<Vec<_>>(),
                r.notes
            );
            let terms = pg_type(QD_BACK_DB, QD, "terms").await?;
            check!(terms == "sparsevec(10)", "terms is {terms}");
            check!(
                r.notes
                    .iter()
                    .any(|n| n.contains("sparsevec(10)") && n.contains("índice más alto")),
                "the run doesn't say the dimension it took: {:?}",
                r.notes
            );
            // Qdrant keeps no type for a payload field without an index (the plan into Qdrant
            // says so): `created` comes back as text, whose value is the timestamp's.
            let q = |created: &str| {
                format!(
                    "SELECT id, name, price::float8, active, {created}, meta::text, emb::text, \
                 half::text, terms::text FROM {QD} ORDER BY id"
                )
            };
            let want = rows(&pgvector(QD_DB), &q("created::text")).await?;
            let got = rows(&pgvector(QD_BACK_DB), &q("created::timestamp::text")).await?;
            println!("source: {want:?}\nback:   {got:?}");
            check!(got.len() == want.len(), "rows: {got:?}");
            for (g, w) in got.iter().zip(&want) {
                let id = int(&w[0]);
                check!(int(&g[0]) == id, "ids: {got:?}");
                check!(g[1] == w[1], "{id}: name {:?} / {:?}", g[1], w[1]);
                let f = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
                check!(f(&g[2]) == f(&w[2]), "{id}: price {:?} / {:?}", g[2], w[2]);
                check!(g[3] == w[3], "{id}: active {:?} / {:?}", g[3], w[3]);
                check!(g[4] == w[4], "{id}: created {:?} / {:?}", g[4], w[4]);
                check!(
                    json_cell(&g[5]) == json_cell(&w[5]),
                    "{id}: meta {:?} / {:?}",
                    g[5],
                    w[5]
                );
                for (k, name) in [(6, "emb"), (7, "half")] {
                    let (a, b) = (dense(&g[k]), dense(&w[k]));
                    check!(
                        match (&a, &b) {
                            (Some(a), Some(b)) => close(a, b),
                            (None, None) => true,
                            _ => false,
                        },
                        "{id}: {name} {:?} / {:?}",
                        g[k],
                        w[k]
                    );
                }
                // Each one with the column's dimension (Qdrant's highest index, 9, plus one).
                let (a, b) = (sparse_pairs(&g[8]), sparse_pairs(&w[8]));
                check!(
                    a.as_ref().map(|s| &s.0) == b.as_ref().map(|s| &s.0),
                    "{id}: terms {:?} / {:?}",
                    g[8],
                    w[8]
                );
                check!(
                    a.as_ref().is_none_or(|s| s.1 == Some(10)),
                    "{id}: terms {:?} hasn't the column's 10 dimensions",
                    g[8]
                );
            }
            // A distance between any two migrated rows: pgvector refuses vectors of different
            // dimensions. Row 1 by itself: 0.5² + 0.25², negated by `<#>`; rows 1 and 4 share no
            // position.
            let d = rows(
                &pgvector(QD_BACK_DB),
                &format!(
                "SELECT a.id, b.id, (a.terms <#> b.terms)::float8 FROM {QD} a CROSS JOIN {QD} b \
                 WHERE a.terms IS NOT NULL AND b.terms IS NOT NULL ORDER BY 1, 2"
            ),
            )
            .await?;
            println!("inner products: {d:?}");
            check!(d.len() == 9, "pairs: {d:?}");
            let ip = |a: i64, b: i64| {
                d.iter()
                    .find(|r| int(&r[0]) == a && int(&r[1]) == b)
                    .and_then(|r| r[2].as_f64().or_else(|| r[2].as_str()?.parse().ok()))
            };
            check!(
                ip(1, 1).is_some_and(|x| (x + 0.3125).abs() < 1e-6),
                "1·1: {d:?}"
            );
            check!(ip(1, 4).is_some_and(|x| x.abs() < 1e-6), "1·4: {d:?}");

            // Into a table that declares the source's types (`sparsevec(10)` among them): a sparse
            // vector takes the column's dimensions, and every row comes back as it was.
            sql(
                &pgvector(QD_BACK_DB),
                &format!("DROP TABLE {QD}; CREATE TABLE {QD} ({QD_COLUMNS})"),
            )
            .await?;
            let r = migrate(
                &e,
                "qd-back-typed",
                plan_args("", QD, "postgres"),
                QD_BACK_DB,
            )
            .await?;
            println!(
                "postgres run (declared types): {:?}",
                r.tables
                    .iter()
                    .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                    .collect::<Vec<_>>()
            );
            let got = rows(&pgvector(QD_BACK_DB), &q("created::text")).await?;
            println!("back (declared types): {got:?}");
            check!(got == want, "declared types: {got:?}\nwant: {want:?}");

            // A table that was already there keeps its dimension, other than the data's: the
            // source isn't read for it.
            sql(
                &pgvector(QD_BACK_DB),
                &format!(
                    "DROP TABLE {QD}; CREATE TABLE {QD} ({})",
                    QD_COLUMNS.replace("sparsevec(10)", "sparsevec(12)")
                ),
            )
            .await?;
            let r = migrate(&e, "qd-back-12", plan_args("", QD, "postgres"), QD_BACK_DB).await?;
            let terms = pg_type(QD_BACK_DB, QD, "terms").await?;
            check!(terms == "sparsevec(12)", "terms is {terms}");
            check!(
                !r.notes.iter().any(|n| n.contains("índice más alto")),
                "a table that was there took the data's dimension: {:?}",
                r.notes
            );
            let got = rows(
                &pgvector(QD_BACK_DB),
                &format!("SELECT id, terms::text FROM {QD} WHERE terms IS NOT NULL ORDER BY id"),
            )
            .await?;
            check!(
                got.len() == 3
                    && got
                        .iter()
                        .all(|r| sparse_pairs(&r[1]).is_some_and(|s| s.1 == Some(12))),
                "into sparsevec(12): {got:?}"
            );

            // An empty collection has no index to take it from: `sparsevec` stays without a
            // dimension, as before, and the run says so.
            sql(
                &qdrant(),
                &format!(
                    "POST /collections/{QD}/points/delete?wait=true\n{{\"points\": [1, 2, 3, 4]}}"
                ),
            )
            .await?;
            sql(&pgvector(QD_BACK_DB), &format!("DROP TABLE {QD}")).await?;
            let r = migrate(
                &e,
                "qd-back-empty",
                plan_args("", QD, "postgres"),
                QD_BACK_DB,
            )
            .await?;
            println!("postgres run (empty): {:?}", r.notes);
            let terms = pg_type(QD_BACK_DB, QD, "terms").await?;
            check!(terms == "sparsevec", "terms is {terms}");
            check!(
                r.notes
                    .iter()
                    .any(|n| n.contains("terms") && n.contains("no tiene datos")),
                "the run doesn't say the source had no data: {:?}",
                r.notes
            );
            Ok(())
        };
    guarded(body, clean()).await;
}

// -- Chroma: a pgvector table into a collection, and back --------------------------------------------

const CH: &str = "zz_migvec_ch";
const CH_DB: &str = "dbine_e2e_migvec_ch";
const CH_BACK_DB: &str = "dbine_e2e_migvec_chback";
/// The source table's columns: Chroma's own server keeps no sparse vectors, so there's none.
const CH_COLUMNS: &str = "id int PRIMARY KEY, name text, document text, price numeric(10,2), \
    active boolean, created timestamp, meta jsonb, emb vector(4), half halfvec(3)";

fn chroma() -> ConnectionConfig {
    ConnectionConfig {
        driver: "chroma".into(),
        host: env_or("DBINE_TEST_CHROMA_URL", "http://127.0.0.1:25064"),
        ..Default::default()
    }
}

/// The first result of a Chroma request (the driver's console), each row by column name.
async fn ch_rows(text: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(&chroma(), text).await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// Drops collection `c` when it's there, its records first: Chroma 1.4's own server leaves a
/// dropped collection's list metadata behind, and new records of any collection pick it up.
async fn ch_drop(c: &str) -> Res<()> {
    let list = ch_rows("GET /collections").await?;
    if list
        .iter()
        .any(|r| r.get("name").and_then(Value::as_str) == Some(c))
    {
        let ids: Vec<Value> = ch_rows(&format!(
            "POST /collections/{c}/get\n{{\"limit\": 10000, \"include\": []}}"
        ))
        .await?
        .iter()
        .filter_map(|r| r.get("id").cloned())
        .collect();
        if !ids.is_empty() {
            sql(
                &chroma(),
                &format!(
                    "POST /collections/{c}/delete\n{}",
                    serde_json::json!({ "ids": ids })
                ),
            )
            .await?;
        }
        sql(&chroma(), &format!("DELETE /collections/{c}")).await?;
    }
    Ok(())
}

/// The source: every kind of column a pgvector table has, some NULL, but an embedding in every
/// row (Chroma needs one in each record); an HNSW cosine index (with its `m` and
/// `ef_construction`) on `emb`, a plain one on `name` (not needed in Chroma: every metadata key
/// has its own), and a second vector without an index.
async fn pg_ch_source() -> Res<()> {
    pg_db(CH_DB).await?;
    sql(
        &pgvector(CH_DB),
        &format!(
            "CREATE TABLE {CH} ({CH_COLUMNS}); \
             CREATE INDEX {CH}_emb ON {CH} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {CH}_name ON {CH} (name); \
             INSERT INTO {CH} VALUES \
             (1, 'uno', 'el primero', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]'), \
             (2, 'dos', NULL, NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL), \
             (3, NULL, 'el tercero', 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', '[2,2,0,1]', '[1,2,3]'), \
             (4, 'cuatro', '', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]')"
        ),
    )
    .await
    .map(|_| ())
}

/// Each record's document and metadata, as `pg_ch_source` writes them (a NULL is a key left out;
/// a JSON object is its text, a JSON list and the second vector are lists).
fn want_records() -> Vec<(&'static str, Value, Value)> {
    use serde_json::json;
    vec![
        (
            "1",
            json!("el primero"),
            json!({"name": "uno", "price": 12.5, "active": true, "created": "2024-01-31 10:00:00",
                   "meta": {"a": 1, "tags": ["x", "y"]}, "half": [0.5, 0.25, 1.0]}),
        ),
        ("2", Value::Null, json!({"name": "dos", "active": false})),
        (
            "3",
            json!("el tercero"),
            json!({"price": 3.0, "created": "2023-06-01 00:00:00.500000", "meta": [1, 2],
                   "half": [1.0, 2.0, 3.0]}),
        ),
        (
            "4",
            json!(""),
            json!({"name": "cuatro", "price": 0.25, "active": true, "created": "1999-12-31 23:59:59",
                   "meta": {}, "half": [0.0, 0.0, 0.0]}),
        ),
    ]
}

/// `v` with every number as a float: a list of numbers whose values are whole goes as integers
/// (`[1, 2, 3]`), which Chroma keeps as they come.
fn as_floats(v: &Value) -> Value {
    match v {
        Value::Number(n) => n
            .as_f64()
            .and_then(serde_json::Number::from_f64)
            .map_or(Value::Null, Value::Number),
        Value::Array(a) => Value::Array(a.iter().map(as_floats).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, x)| (k.clone(), as_floats(x))).collect())
        }
        other => other.clone(),
    }
}

fn want_embeddings() -> Vec<(&'static str, Vec<f64>)> {
    vec![
        ("1", vec![1.0, 0.0, 0.0, 0.0]),
        ("2", vec![0.0, 0.6, 0.0, 0.8]),
        ("3", vec![2.0, 2.0, 0.0, 1.0]),
        ("4", vec![0.5, -0.5, 0.5, 0.5]),
    ]
}

/// Migrates the source table into Chroma through the migration's code (no column left out);
/// its plan.
async fn pg_into_chroma(tag: &str) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(CH_DB)), ("tgt", &chroma())]);
    let p = plan(&e.state, &plan_args(CH_DB, CH, "chroma"))
        .await
        .map_err(|e| e.to_string())?;
    println!("chroma plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(CH_DB, CH, "chroma"), "").await?;
    println!(
        "chroma run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// pgvector → Chroma: the integer key is the record's id, as text; `document` is the record's
/// document; the indexed vector is the embedding, with its index's space and parameters; the
/// other vector is a metadata list of numbers (the plan says what it loses) and a JSON object
/// its text; every other column with a value is a metadata key, typed by its value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-chroma"]
async fn vector_live_migration_moves_a_pgvector_table_into_chroma() {
    let clean = || async {
        pg_db_drop(CH_DB).await?;
        ch_drop(CH).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_ch_source().await?;
        let p = pg_into_chroma("ch").await?;
        check!(
            issues_of(&p, IssueCode::TypeApproximated)
                .iter()
                .any(|i| i.object.as_deref() == Some("half")
                    && i.message.contains("un solo embedding")),
            "the plan doesn't say half loses its index: {:?}",
            p.issues
        );
        check!(
            issues_of(&p, IssueCode::IdentifierRenamed)
                .iter()
                .any(|i| i.object.as_deref() == Some("emb")),
            "the plan doesn't say emb is the embedding: {:?}",
            p.issues
        );

        // The collection: its index and space.
        let info = ch_rows(&format!("GET /collections/{CH}")).await?;
        let info = info.first().ok_or("no collection info")?;
        println!("collection: {info:?}");
        let config = json_cell(info.get("configuration_json").ok_or("no configuration")?);
        let hnsw = &config["hnsw"];
        check!(hnsw["space"] == "cosine", "space: {config}");
        check!(hnsw["max_neighbors"] == 24, "max_neighbors: {config}");
        check!(hnsw["ef_construction"] == 80, "ef_construction: {config}");
        check!(
            info.get("dimension").map(int) == Some(4),
            "dimension: {info:?}"
        );

        // The records.
        let records = ch_rows(&format!(
            "POST /collections/{CH}/get\n{{\"limit\": 100, \"include\": [\"documents\", \"metadatas\", \"embeddings\"]}}"
        ))
        .await?;
        println!("records: {records:?}");
        let mut ids: Vec<&str> = records
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_str))
            .collect();
        ids.sort();
        check!(ids == ["1", "2", "3", "4"], "record ids: {ids:?}");
        let record = |id: &str| {
            records
                .iter()
                .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
                .expect("record")
        };
        for (id, doc, want) in want_records() {
            let r = record(id);
            check!(
                r.get("document").cloned().unwrap_or(Value::Null) == doc,
                "record {id}: document {:?}, want {doc}",
                r.get("document")
            );
            let got: serde_json::Map<String, Value> = r
                .iter()
                .filter(|(k, v)| {
                    !matches!(k.as_str(), "id" | "document" | "embedding") && !v.is_null()
                })
                .map(|(k, v)| {
                    let v = if k == "meta" || k == "half" {
                        json_cell(v)
                    } else {
                        v.clone()
                    };
                    (k.clone(), v)
                })
                .collect();
            check!(
                as_floats(&Value::Object(got.clone())) == as_floats(&want),
                "record {id}: metadata {got:?}, want {want}"
            );
        }
        for (id, want) in want_embeddings() {
            let got = record(id).get("embedding").and_then(dense);
            check!(
                got.as_ref().is_some_and(|g| close(g, &want)),
                "record {id}: embedding {got:?}, want {want:?}"
            );
        }
        // The types Chroma records, from the values: the metadata's inverted indexes filter.
        let found = ch_rows(&format!(
            "POST /collections/{CH}/get\n{{\"where\": {{\"$and\": [{{\"active\": true}}, {{\"price\": {{\"$gt\": 1}}}}]}}}}"
        ))
        .await?;
        check!(
            found.len() == 1 && found[0].get("id").and_then(Value::as_str) == Some("1"),
            "filter: {found:?}"
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

/// Chroma → pgvector: the collection migrated above goes back into a new database; the id is
/// text, the document and the metadata keys are columns typed by their values (lists as
/// jsonb), the embedding is a `vector(4)` with the collection's cosine index, and every value
/// is the source's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-chroma"]
async fn vector_live_migration_moves_a_chroma_collection_back_into_pgvector() {
    let clean = || async {
        pg_db_drop(CH_DB).await?;
        pg_db_drop(CH_BACK_DB).await?;
        ch_drop(CH).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_ch_source().await?;
        pg_into_chroma("ch-there").await?;
        pg_db(CH_BACK_DB).await?;
        let e = env(
            "ch-back",
            &[("src", &chroma()), ("tgt", &pgvector(CH_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", CH, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(&e, "ch-back", plan_args("", CH, "postgres"), CH_BACK_DB).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        for (column, want) in [
            ("id", "text"),
            ("document", "text"),
            ("name", "text"),
            ("price", "double precision"),
            ("active", "boolean"),
            ("created", "text"),
            // Lists in the collection: jsonb (`meta` has a list in one record, objects as
            // text in others; `half`, the second vector, is a list of numbers).
            ("meta", "jsonb"),
            ("half", "jsonb"),
            ("embedding", "vector(4)"),
        ] {
            let got = pg_type(CH_BACK_DB, CH, column).await?;
            check!(got == want, "{column} is {got}, want {want}");
        }
        let index = rows(
            &pgvector(CH_BACK_DB),
            &format!("SELECT indexdef FROM pg_indexes WHERE tablename = '{CH}' AND indexdef LIKE '%hnsw%'"),
        )
        .await?;
        check!(
            index.len() == 1
                && index[0][0]
                    .as_str()
                    .is_some_and(|d| d.contains("vector_cosine_ops")),
            "the embedding's index: {index:?}"
        );
        let want = rows(
            &pgvector(CH_DB),
            &format!(
                "SELECT id::text, document, name, price::float8, active, created::timestamp::text, \
                 meta::text, half::text, emb::text FROM {CH} ORDER BY id"
            ),
        )
        .await?;
        let got = rows(
            &pgvector(CH_BACK_DB),
            &format!(
                "SELECT id, document, name, price, active, created::timestamp::text, meta, half, \
                 embedding::text FROM {CH} ORDER BY id::int"
            ),
        )
        .await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = w[0].as_str().unwrap_or_default().to_string();
            check!(g[0] == w[0], "ids: {got:?}");
            for (k, name) in [(1, "document"), (2, "name"), (4, "active"), (5, "created")] {
                check!(g[k] == w[k], "{id}: {name} {:?} / {:?}", g[k], w[k]);
            }
            let f = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
            check!(f(&g[3]) == f(&w[3]), "{id}: price {:?} / {:?}", g[3], w[3]);
            check!(
                json_cell(&g[6]) == json_cell(&w[6]),
                "{id}: meta {:?} / {:?}",
                g[6],
                w[6]
            );
            for (k, name) in [(7, "half"), (8, "embedding")] {
                let (a, b) = (dense(&g[k]), dense(&w[k]));
                check!(
                    match (&a, &b) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "{id}: {name} {:?} / {:?}",
                    g[k],
                    w[k]
                );
            }
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Pinecone: a pgvector table into an index of Pinecone Local, and back ------------------------
//
// Pinecone Local (`dbine-test-pinecone`, `DBINE_TEST_PINECONE_URL`, default
// `http://127.0.0.1:25076`) holds at most three indexes: these tests take one at a time (a
// lock), named `dbine-it-mig-*`. It drops the sparse values of a dense index's records, so a
// hybrid index (a dense and a sparse vector) can't be checked on it: the dense and the sparse
// index are checked each on their own.

static PC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The pgvector table and its Pinecone index (the dialect's name for it).
const PC: &str = "dbine_it_mig_pc";
const PC_INDEX: &str = "dbine-it-mig-pc";
const PC_DB: &str = "dbine_e2e_migvec_pc";
const PC_BACK_DB: &str = "dbine_e2e_migvec_pcback";
const PCS: &str = "dbine_it_mig_pcs";
const PCS_INDEX: &str = "dbine-it-mig-pcs";

/// Pinecone Local, asked in API `version` (it makes sparse indexes only in 2025-01).
fn pinecone(version: Option<&str>) -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "pinecone".into(),
        host: env_or("DBINE_TEST_PINECONE_URL", "http://127.0.0.1:25076"),
        ..Default::default()
    };
    c.options.insert("api_key".into(), "test-key".into());
    if let Some(v) = version {
        c.options.insert("api_version".into(), v.into());
    }
    c
}

/// [`env`] with the Pinecone connections' API key where the keychain would keep it.
fn pc_env(tag: &str, conns: &[(&str, &ConnectionConfig)]) -> Env {
    let e = env(tag, conns);
    for (id, cfg) in conns.iter().filter(|(_, c)| c.driver == "pinecone") {
        let key = cfg.option("api_key").unwrap_or_default().to_string();
        e.state.keychain_cache.insert(
            id.to_string(),
            [("api_key".to_string(), key)].into_iter().collect(),
        );
    }
    e
}

/// The first result of a Pinecone console request, each row by column name.
async fn pc_rows(cfg: &ConnectionConfig, text: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(cfg, text).await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// Deletes index `name` when it's there.
async fn pc_drop(name: &str) -> Res<()> {
    let list = pc_rows(&pinecone(None), "GET /indexes").await?;
    if list
        .iter()
        .any(|i| i.get("name").and_then(Value::as_str) == Some(name))
    {
        sql(&pinecone(None), &format!("DELETE /indexes/{name}")).await?;
    }
    Ok(())
}

/// Every record of index `name`'s default namespace, listed and fetched.
async fn pc_records(
    cfg: &ConnectionConfig,
    name: &str,
) -> Res<Vec<serde_json::Map<String, Value>>> {
    pc_rows(
        cfg,
        &format!("GET /indexes/{name}/vectors/list?limit=100&fetch=true"),
    )
    .await
}

/// The record with id `id`.
fn record<'a>(
    records: &'a [serde_json::Map<String, Value>],
    id: &str,
) -> Res<&'a serde_json::Map<String, Value>> {
    records
        .iter()
        .find(|r| r.get("id").and_then(Value::as_str) == Some(id))
        .ok_or(format!("no record {id}: {records:?}"))
}

/// The dense source: a key, metadata of every kind (some NULL), an HNSW cosine index on the
/// vector (with its `m`, which Pinecone doesn't take) and a plain one on `name` (the only
/// field indexed for filtering).
async fn pg_pc_source() -> Res<()> {
    pg_db(PC_DB).await?;
    sql(
        &pgvector(PC_DB),
        &format!(
            "CREATE TABLE {PC} (id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
               created timestamp, tags text[], meta jsonb, emb vector(4) NOT NULL); \
             CREATE INDEX {PC}_emb ON {PC} USING hnsw (emb vector_cosine_ops) WITH (m = 16); \
             CREATE INDEX {PC}_name ON {PC} (name); \
             INSERT INTO {PC} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{x,y}}', '{{\"a\": 1}}', '[1,0,0,0]'), \
             (2, 'dos', NULL, false, NULL, NULL, NULL, '[0,0.6,0,0.8]'), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '{{}}', '[1, 2]', '[0,0,1,0]'), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{z}}', '{{}}', '[0.5,-0.5,0.5,0.5]')"
        ),
    )
    .await
    .map(|_| ())
}

/// Each record's metadata as the load writes it (a NULL is a key left out): numbers as
/// numbers, timestamps as their text, lists of text as lists, other JSON as its text.
fn want_metadata() -> Vec<(&'static str, Value)> {
    use serde_json::json;
    vec![
        (
            "1",
            json!({"name": "uno", "price": 12.5, "active": true, "created": "2024-01-31 10:00:00",
                   "tags": ["x", "y"], "meta": "{\"a\":1}"}),
        ),
        ("2", json!({"name": "dos", "active": false})),
        (
            "3",
            json!({"price": 3.0, "created": "2023-06-01 00:00:00.500000", "tags": [], "meta": "[1,2]"}),
        ),
        (
            "4",
            json!({"name": "cuatro", "price": 0.25, "active": true, "created": "1999-12-31 23:59:59",
                   "tags": ["z"], "meta": "{}"}),
        ),
    ]
}

/// pgvector → Pinecone → pgvector, through the migration's code: the integer key is the
/// record's id (as text), the vector is `values` with the index's cosine metric (Pinecone picks
/// the algorithm: HNSW's `m` is said to go), every column with a value is in the metadata,
/// `name` is the field indexed for filtering. Back, the index becomes a table again, and its
/// rows are the source's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-pinecone"]
async fn vector_live_migration_moves_a_pgvector_table_into_pinecone_and_back() {
    let _one = PC_LOCK.lock().await;
    let clean = || async {
        pg_db_drop(PC_DB).await?;
        pg_db_drop(PC_BACK_DB).await?;
        pc_drop(PC_INDEX).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_pc_source().await?;
        let e = pc_env("pc", &[("src", &pgvector(PC_DB)), ("tgt", &pinecone(None))]);
        let p = plan(&e.state, &plan_args(PC_DB, PC, "pinecone"))
            .await
            .map_err(|e| e.to_string())?;
        println!("pinecone plan:\n{}\nissues: {:?}", p.script, p.issues);
        check!(
            p.script.contains(&format!("\"name\": \"{PC_INDEX}\"")),
            "the index isn't {PC_INDEX}: {}",
            p.script
        );
        check!(
            issues_of(&p, IssueCode::IndexChanged)
                .iter()
                .any(|i| i.object.as_deref() == Some(&format!("{PC}_emb"))
                    && i.message.contains("algoritmo")),
            "the plan doesn't say Pinecone picks the algorithm: {:?}",
            p.issues
        );
        let r = migrate(&e, "pc", plan_args(PC_DB, PC, "pinecone"), "").await?;
        println!(
            "pinecone run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        check!(
            !r.notes.iter().any(|n| n.contains("no se copian")),
            "columns left out: {:?}",
            r.notes
        );

        // The index.
        let info = pc_rows(&pinecone(None), &format!("GET /indexes/{PC_INDEX}")).await?;
        let info = info.first().ok_or("no index description")?;
        println!("index: {info:?}");
        check!(
            int(info.get("dimension").unwrap_or(&Value::Null)) == 4,
            "{info:?}"
        );
        check!(
            info.get("metric").and_then(Value::as_str) == Some("cosine"),
            "{info:?}"
        );

        // Its records.
        let records = pc_records(&pinecone(None), PC_INDEX).await?;
        println!("records: {records:?}");
        check!(records.len() == 4, "records: {records:?}");
        for (id, want) in want_metadata() {
            let r = record(&records, id)?;
            // Pinecone's numbers are 64-bit floats: 3 and 3.0 are one number.
            let float = |v: Value| match v.as_f64() {
                Some(f) if v.is_number() => serde_json::json!(f),
                _ => v,
            };
            let got: serde_json::Map<String, Value> = r
                .iter()
                .filter(|(k, v)| !matches!(k.as_str(), "id" | "values") && !v.is_null())
                .map(|(k, v)| {
                    // A list of text comes as its JSON text.
                    let v = if k == "tags" { json_cell(v) } else { v.clone() };
                    (k.clone(), float(v))
                })
                .collect();
            let want: serde_json::Map<String, Value> = want
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|(k, v)| (k, float(v)))
                .collect();
            check!(got == want, "record {id}: metadata {got:?}, want {want:?}");
        }
        let want_values = [
            ("1", vec![1.0, 0.0, 0.0, 0.0]),
            ("2", vec![0.0, 0.6, 0.0, 0.8]),
            ("3", vec![0.0, 0.0, 1.0, 0.0]),
            ("4", vec![0.5, -0.5, 0.5, 0.5]),
        ];
        for (id, want) in &want_values {
            let got = record(&records, id)?.get("values").and_then(dense);
            check!(
                got.as_deref().is_some_and(|g| close(g, want)),
                "record {id}: values {got:?}, want {want:?}"
            );
        }

        // Back into pgvector, a new database.
        pg_db(PC_BACK_DB).await?;
        let e = pc_env(
            "pc-back",
            &[("src", &pinecone(None)), ("tgt", &pgvector(PC_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", PC_INDEX, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(
            &e,
            "pc-back",
            plan_args("", PC_INDEX, "postgres"),
            PC_BACK_DB,
        )
        .await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        for (column, want) in [
            ("id", "text"),
            ("name", "text"),
            ("price", "double precision"),
            ("active", "boolean"),
            ("tags", "text[]"),
            ("values", "vector(4)"),
        ] {
            let got = pg_type(PC_BACK_DB, &format!("\"{PC_INDEX}\""), column).await?;
            check!(got == want, "{column} is {got}, want {want}");
        }
        let want = rows(
            &pgvector(PC_DB),
            &format!(
                "SELECT id::text, name, price::float8, active, created::text, tags::text, meta::text, \
                 emb::text FROM {PC} ORDER BY id"
            ),
        )
        .await?;
        let got = rows(
            &pgvector(PC_BACK_DB),
            &format!(
                "SELECT id, name, price, active, created::timestamp::text, tags::text, meta, \
                 \"values\"::text FROM \"{PC_INDEX}\" ORDER BY id"
            ),
        )
        .await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = &w[0];
            check!(g[0] == w[0], "ids: {got:?}");
            check!(g[1] == w[1], "{id}: name {:?} / {:?}", g[1], w[1]);
            let f = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
            check!(f(&g[2]) == f(&w[2]), "{id}: price {:?} / {:?}", g[2], w[2]);
            check!(g[3] == w[3], "{id}: active {:?} / {:?}", g[3], w[3]);
            check!(g[4] == w[4], "{id}: created {:?} / {:?}", g[4], w[4]);
            check!(g[5] == w[5], "{id}: tags {:?} / {:?}", g[5], w[5]);
            check!(
                json_cell(&g[6]) == json_cell(&w[6]),
                "{id}: meta {:?} / {:?}",
                g[6],
                w[6]
            );
            let (a, b) = (dense(&g[7]), dense(&w[7]));
            check!(
                matches!((&a, &b), (Some(a), Some(b)) if close(a, b)),
                "{id}: values {:?} / {:?}",
                g[7],
                w[7]
            );
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

/// A sparse vector alone: pgvector's `sparsevec` into a sparse index of Pinecone (by dot
/// product, positions from 0: pgvector's `{1:0.5}` is Pinecone's index 0), and back into a
/// `sparsevec` that takes its dimension from the highest index in the data (9, from 0:
/// `sparsevec(10)`), positions back from 1.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-pinecone"]
async fn vector_live_migration_moves_pgvector_sparse_vectors_through_pinecone() {
    let _one = PC_LOCK.lock().await;
    let clean = || async {
        pg_db_drop(PC_DB).await?;
        pg_db_drop(PC_BACK_DB).await?;
        pc_drop(PCS_INDEX).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_db(PC_DB).await?;
        sql(
            &pgvector(PC_DB),
            &format!(
                "CREATE TABLE {PCS} (id text PRIMARY KEY, lang text, terms sparsevec(10) NOT NULL); \
                 INSERT INTO {PCS} VALUES ('a', 'en', '{{1:0.5,3:0.25}}/10'), ('b', NULL, '{{10:1}}/10'), \
                 ('c', 'es', '{{2:-1.5,7:0.75}}/10')"
            ),
        )
        .await?;
        // Pinecone Local makes sparse indexes only in API 2025-01.
        let target = pinecone(Some("2025-01"));
        let e = pc_env("pcs", &[("src", &pgvector(PC_DB)), ("tgt", &target)]);
        let p = plan(&e.state, &plan_args(PC_DB, PCS, "pinecone"))
            .await
            .map_err(|e| e.to_string())?;
        println!("pinecone plan:\n{}\nissues: {:?}", p.script, p.issues);
        check!(
            p.script.contains("\"vector_type\": \"sparse\""),
            "not a sparse index: {}",
            p.script
        );
        let r = migrate(&e, "pcs", plan_args(PC_DB, PCS, "pinecone"), "").await?;
        println!("pinecone run: {:?}", r.notes);
        let records = pc_records(&target, PCS_INDEX).await?;
        println!("records: {records:?}");
        check!(records.len() == 3, "records: {records:?}");
        for (id, want) in [
            ("a", vec![(0, 0.5), (2, 0.25)]),
            ("b", vec![(9, 1.0)]),
            ("c", vec![(1, -1.5), (6, 0.75)]),
        ] {
            let got = record(&records, id)?
                .get("sparse_values")
                .and_then(sparse_pairs)
                .map(|(p, _)| p);
            check!(
                got.as_ref() == Some(&want),
                "record {id}: sparse_values {got:?}, want {want:?}"
            );
        }

        pg_db(PC_BACK_DB).await?;
        let e = pc_env(
            "pcs-back",
            &[("src", &target), ("tgt", &pgvector(PC_BACK_DB))],
        );
        let r = migrate(
            &e,
            "pcs-back",
            plan_args("", PCS_INDEX, "postgres"),
            PC_BACK_DB,
        )
        .await?;
        println!("postgres run: {:?}", r.notes);
        let ty = pg_type(PC_BACK_DB, &format!("\"{PCS_INDEX}\""), "sparse_values").await?;
        check!(ty == "sparsevec(10)", "sparse_values is {ty}");
        let want = rows(
            &pgvector(PC_DB),
            &format!("SELECT id, lang, terms::text FROM {PCS} ORDER BY id"),
        )
        .await?;
        let got = rows(
            &pgvector(PC_BACK_DB),
            &format!("SELECT id, lang, sparse_values::text FROM \"{PCS_INDEX}\" ORDER BY id"),
        )
        .await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got == want, "back: {got:?}\nwant: {want:?}");
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- LanceDB: a pgvector table into a LanceDB folder, and back ----------------------------------------

const LN: &str = "zz_migvec_ln";
const LN_DB: &str = "dbine_e2e_migvec_ln";
const LN_BACK_DB: &str = "dbine_e2e_migvec_lnback";
/// The source table's columns: a vector with an HNSW cosine index, a half-precision one
/// without one, bits with a Hamming index, a sparse one, and the usual payload.
const LN_COLUMNS: &str = "id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
    created timestamp, meta jsonb, emb vector(4), half halfvec(3), flags bit(8), terms sparsevec(10)";

/// A LanceDB folder under the temp dir, gone at the end; its config.
struct LanceFolder(PathBuf);

impl LanceFolder {
    fn new(tag: &str) -> Self {
        LanceFolder(std::env::temp_dir().join(format!(
            "dbine-migvec-lance-{tag}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        )))
    }

    fn cfg(&self) -> ConnectionConfig {
        ConnectionConfig {
            driver: "lancedb".into(),
            host: self.0.to_string_lossy().into_owned(),
            ..Default::default()
        }
    }
}

impl Drop for LanceFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn pg_ln_source() -> Res<()> {
    pg_db(LN_DB).await?;
    sql(
        &pgvector(LN_DB),
        &format!(
            "CREATE TABLE {LN} ({LN_COLUMNS}); \
             CREATE INDEX {LN}_emb ON {LN} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {LN}_name ON {LN} (name); \
             CREATE INDEX {LN}_flags ON {LN} USING hnsw (flags bit_hamming_ops); \
             INSERT INTO {LN} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]', B'10100000', '{{1:0.5,3:0.25}}/10'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL, B'11111111', '{{10:1}}/10'), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', NULL, '[1,2,3]', NULL, NULL), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]', \
              B'00000001', '{{2:-1.5,7:0.75}}/10')"
        ),
    )
    .await
    .map(|_| ())
}

/// The rows of `LN` in LanceDB folder `cfg`, by id: each column's cell.
async fn ln_rows(cfg: &ConnectionConfig) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(cfg, &format!("SELECT * FROM {LN} ORDER BY id")).await?;
    let r = out
        .results
        .into_iter()
        .find(|r| !r.columns.is_empty())
        .ok_or("no result")?;
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// Migrates the source table into the LanceDB folder through the migration's code; its plan.
async fn pg_into_lance(tag: &str, folder: &LanceFolder) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(LN_DB)), ("tgt", &folder.cfg())]);
    let p = plan(&e.state, &plan_args(LN_DB, LN, "lancedb"))
        .await
        .map_err(|e| e.to_string())?;
    println!("lancedb plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(LN_DB, LN, "lancedb"), "").await?;
    println!(
        "lancedb run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// pgvector → LanceDB: every column with its value; the vectors as fixed-size lists of their
/// element (bits a byte 0 or 1 each, searched by Hamming as before); the sparse vector as its
/// text; HNSW cosine as IVF_HNSW_SQ with its `m` and `ef_construction`; the vector without an
/// index gets L2 (said in the plan); the key is the table's unenforced primary key. The
/// table is searched by LanceDB's own vector search afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector"]
async fn vector_live_migration_moves_a_pgvector_table_into_lancedb() {
    let folder = LanceFolder::new("into");
    let clean = || async { pg_db_drop(LN_DB).await };
    clean().await.expect("clean up first");
    let body = async {
        pg_ln_source().await?;
        let p = pg_into_lance("ln", &folder).await?;
        check!(
            p.issues
                .iter()
                .any(|i| i.object.as_deref() == Some("half") && i.message.contains("L2")),
            "the plan doesn't say the vector without an index gets L2: {:?}",
            p.issues
        );
        let cfg = folder.cfg();
        let mut s = open(&cfg).await?;
        let schema = s.database_schema().await.map_err(|e| e.to_string())?;
        let t = schema.iter().find(|t| t.name == LN).ok_or("no table")?;
        let ty = |c: &str| {
            t.columns
                .iter()
                .find(|x| x.name == c)
                .map(|x| x.data_type.clone())
                .unwrap_or_default()
        };
        println!("lancedb table: {t:?}");
        for (c, want) in [
            ("id", "INT"),
            ("name", "VARCHAR"),
            ("price", "DECIMAL(10,2)"),
            ("active", "BOOLEAN"),
            ("created", "TIMESTAMP"),
            ("meta", "VARCHAR"),
            ("emb", "FLOAT[4]"),
            ("half", "FLOAT16[3]"),
            ("flags", "UTINYINT[8]"),
            ("terms", "VARCHAR"),
        ] {
            check!(ty(c) == want, "{c}: {} (want {want})", ty(c));
        }
        check!(
            t.primary_key.as_ref().is_some_and(|k| k.columns == ["id"]),
            "key: {:?}",
            t.primary_key
        );
        let emb = t
            .indexes
            .iter()
            .find(|i| i.columns == ["emb"] && i.vector.is_some())
            .ok_or("no index on emb")?;
        let v = emb.vector.as_ref().unwrap();
        check!(v.metric.as_deref() == Some("cosine"), "emb: {v:?}");
        check!(
            v.params.get("m").map(String::as_str) == Some("24"),
            "emb: {v:?}"
        );
        check!(
            v.params.get("ef_construction").map(String::as_str) == Some("80"),
            "emb: {v:?}"
        );
        let half = t
            .indexes
            .iter()
            .find(|i| i.columns == ["half"] && i.vector.is_some())
            .ok_or("no index on half")?;
        check!(
            half.vector.as_ref().unwrap().metric.as_deref() == Some("l2"),
            "half: {half:?}"
        );
        let flags = t
            .indexes
            .iter()
            .find(|i| i.columns == ["flags"] && i.vector.is_some())
            .ok_or("no index on flags")?;
        check!(
            flags.vector.as_ref().unwrap().metric.as_deref() == Some("hamming"),
            "flags: {flags:?}"
        );

        // The rows.
        let rows = ln_rows(&cfg).await?;
        println!("lancedb rows: {rows:?}");
        check!(rows.len() == 4, "rows: {rows:?}");
        let get = |i: usize, c: &str| rows[i].get(c).cloned().unwrap_or(Value::Null);
        check!(get(0, "name") == "uno" && get(2, "name").is_null(), "name");
        let price = |i: usize| {
            let v = get(i, "price");
            v.as_f64().or_else(|| v.as_str()?.parse().ok())
        };
        check!(
            price(0) == Some(12.5) && price(1).is_none(),
            "price: {rows:?}"
        );
        check!(
            get(1, "active") == false && get(2, "active").is_null(),
            "active"
        );
        check!(
            get(0, "created")
                .as_str()
                .is_some_and(|c| c.starts_with("2024-01-31")),
            "created: {:?}",
            get(0, "created")
        );
        check!(
            json_cell(&get(0, "meta")) == serde_json::json!({"a": 1, "tags": ["x", "y"]}),
            "meta: {:?}",
            get(0, "meta")
        );
        for (i, want) in [
            (0, Some(vec![1.0, 0.0, 0.0, 0.0])),
            (1, Some(vec![0.0, 0.6, 0.0, 0.8])),
            (2, None),
            (3, Some(vec![0.5, -0.5, 0.5, 0.5])),
        ] {
            let got = dense(&get(i, "emb"));
            check!(
                match (&got, &want) {
                    (Some(a), Some(b)) => close(a, b),
                    (None, None) => true,
                    _ => false,
                },
                "row {i}: emb {got:?}, want {want:?}"
            );
        }
        let half0 = dense(&get(0, "half")).ok_or("half 0")?;
        check!(close(&half0, &[0.5, 0.25, 1.0]), "half: {half0:?}");
        check!(
            bits(&get(0, "flags")).as_deref() == Some("10100000"),
            "flags: {:?}",
            get(0, "flags")
        );
        check!(
            bits(&get(3, "flags")).as_deref() == Some("00000001"),
            "flags: {:?}",
            get(3, "flags")
        );
        check!(
            get(0, "terms")
                .as_str()
                .is_some_and(|t| t.contains("1:0.5")),
            "terms: {:?}",
            get(0, "terms")
        );

        // LanceDB's own vector search over what was copied.
        let near = rows_of(
            &cfg,
            &format!(
                "SELECT id FROM {LN} ORDER BY distance(emb, [0, 0.6, 0, 0.8], 'metric=cosine') LIMIT 1"
            ),
        )
        .await?;
        check!(int(&near[0][0]) == 2, "nearest: {near:?}");
        Ok(())
    };
    guarded(body, clean()).await;
}

/// The last result's rows of a statement on `cfg`.
async fn rows_of(cfg: &ConnectionConfig, text: &str) -> Res<Vec<Vec<Value>>> {
    rows(cfg, text).await
}

/// LanceDB → pgvector: the table migrated above goes back into a new database: the rows, the
/// dense vectors and the bits are the source's; the HNSW cosine index comes back with its
/// `m` and `ef_construction`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector"]
async fn vector_live_migration_moves_a_lancedb_table_back_into_pgvector() {
    let folder = LanceFolder::new("back");
    let clean = || async {
        pg_db_drop(LN_DB).await?;
        pg_db_drop(LN_BACK_DB).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_ln_source().await?;
        pg_into_lance("ln-there", &folder).await?;
        pg_db(LN_BACK_DB).await?;
        let e = env(
            "ln-back",
            &[("src", &folder.cfg()), ("tgt", &pgvector(LN_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", LN, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(&e, "ln-back", plan_args("", LN, "postgres"), LN_BACK_DB).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        for (c, want) in [("emb", "vector(4)"), ("half", "halfvec(3)")] {
            let got = pg_type(LN_BACK_DB, LN, c).await?;
            check!(got == want, "{c}: {got} (want {want})");
        }
        let q = "SELECT id, name, price::float8, active, created::text, emb::text, half::text \
                 FROM zz_migvec_ln ORDER BY id";
        let want = rows(&pgvector(LN_DB), q).await?;
        let got = rows(&pgvector(LN_BACK_DB), q).await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = int(&w[0]);
            check!(int(&g[0]) == id, "ids: {got:?}");
            for k in 1..=4 {
                check!(g[k] == w[k], "{id}: column {k} {:?} / {:?}", g[k], w[k]);
            }
            for k in [5, 6] {
                let (a, b) = (dense(&g[k]), dense(&w[k]));
                check!(
                    match (&a, &b) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "{id}: vector {k} {:?} / {:?}",
                    g[k],
                    w[k]
                );
            }
        }
        // The index on emb: HNSW, cosine, its parameters.
        let ix = rows(
            &pgvector(LN_BACK_DB),
            &format!("SELECT indexdef FROM pg_indexes WHERE tablename = '{LN}'"),
        )
        .await?;
        println!("indexes back: {ix:?}");
        check!(
            ix.iter()
                .any(|r| r[0].as_str().is_some_and(|d| d.contains("hnsw")
                    && d.contains("vector_cosine_ops")
                    && d.contains("m='24'")
                    && d.contains("ef_construction='80'"))),
            "no HNSW cosine index on emb: {ix:?}"
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Milvus: a pgvector table into a collection, and back --------------------------------------------

const MV: &str = "zz_migvec_mv";
const MV_DB: &str = "dbine_e2e_migvec_mv";
const MV_BACK_DB: &str = "dbine_e2e_migvec_mvback";

fn milvus() -> ConnectionConfig {
    ConnectionConfig {
        driver: "milvus".into(),
        host: env_or("DBINE_TEST_MILVUS_URL", "http://127.0.0.1:25065"),
        database: "default".into(),
        ..Default::default()
    }
}

/// Every entity of collection `c`, each as its values by column name (the driver's console).
async fn mv_rows(c: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(
        &milvus(),
        &format!(
            "POST /v2/vectordb/entities/query\n{{\"collectionName\": \"{c}\", \"filter\": \"\", \"outputFields\": [\"*\"], \"limit\": 100, \"consistencyLevel\": \"Strong\"}}"
        ),
    )
    .await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// Drops collection `c` (Milvus answers OK when it isn't there).
async fn mv_drop(c: &str) -> Res<()> {
    sql(
        &milvus(),
        &format!("POST /v2/vectordb/collections/drop\n{{\"collectionName\": \"{c}\"}}"),
    )
    .await
    .map(|_| ())
}

/// A Milvus sparse vector cell (`{"0": 0.5, "2": 0.25}`) as its `(position, value)` pairs.
fn mv_sparse(v: &Value) -> Option<Pairs> {
    let mut pairs = json_cell(v)
        .as_object()?
        .iter()
        .map(|(k, x)| Some((k.parse::<u64>().ok()?, x.as_f64()?)))
        .collect::<Option<Vec<_>>>()?;
    pairs.sort_by_key(|p| p.0);
    Some(pairs)
}

/// Migrates the source table into Milvus through the migration's code; its plan.
async fn pg_into_milvus(tag: &str) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(MV_DB)), ("tgt", &milvus())]);
    let p = plan(&e.state, &plan_args(MV_DB, MV, "milvus"))
        .await
        .map_err(|e| e.to_string())?;
    println!("milvus plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(MV_DB, MV, "milvus"), "default").await?;
    println!(
        "milvus run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// The pgvector source of the Qdrant tests, in its own database, with a date and no negative
/// value in a sparse vector: Milvus refuses them (the plan says so, and the driver before
/// sending).
async fn pg_mv_source() -> Res<()> {
    pg_db(MV_DB).await?;
    sql(
        &pgvector(MV_DB),
        &format!(
            "CREATE TABLE {MV} ({QD_COLUMNS}, day date); \
             CREATE INDEX {MV}_emb ON {MV} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {MV}_name ON {MV} (name); \
             INSERT INTO {MV} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]', '{{1:0.5,3:0.25}}/10', '2024-01-31'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL, '{{10:1}}/10', NULL), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', NULL, '[1,2,3]', NULL, '2023-06-01'), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]', \
              '{{2:1.5,7:0.75}}/10', '1999-12-31')"
        ),
    )
    .await
    .map(|_| ())
}

/// pgvector → Milvus: the integer key is the Int64 primary key; every column is a typed field;
/// the dense vectors keep their element (float16 too) and their values (Milvus doesn't
/// normalize them); the sparse vector its positions from 0; the HNSW index its metric and
/// parameters, and the vector without an index gets L2.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-milvus"]
async fn vector_live_migration_moves_a_pgvector_table_into_milvus() {
    let clean = || async {
        pg_db_drop(MV_DB).await?;
        mv_drop(MV).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_mv_source().await?;
        let p = pg_into_milvus("mv").await?;
        check!(
            p.issues
                .iter()
                .any(|i| i.object.as_deref() == Some("terms") && i.message.contains("negativos")),
            "the plan doesn't say Milvus refuses negative sparse values: {:?}",
            p.issues
        );

        // The collection: its fields, its key and its indexes.
        let mut s = open(&milvus()).await?;
        let def = s
            .definition(&dbine_driver::ObjectRef {
                kind: "collection".into(),
                schema: None,
                name: MV.into(),
            })
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no definition")?;
        println!("collection:\n{def}");
        let compact: String = def.split_whitespace().collect();
        for want in [
            r#"{"fieldName":"id","dataType":"Int64","isPrimary":true}"#,
            r#""fieldName":"emb","dataType":"FloatVector""#,
            r#""fieldName":"half","dataType":"Float16Vector""#,
            r#""fieldName":"terms","dataType":"SparseFloatVector""#,
            r#""metricType":"COSINE","indexType":"HNSW","params":{"M":24,"efConstruction":80}"#,
        ] {
            check!(compact.contains(want), "{want} not in:\n{def}");
        }
        // The vector without an index, by Euclid: its values as they are.
        check!(
            compact.contains(r#"{"fieldName":"half","indexName":"half","metricType":"L2""#),
            "half's index:\n{def}"
        );

        // The entities.
        let rows = mv_rows(MV).await?;
        println!("entities: {rows:?}");
        let mut ids: Vec<i64> = rows
            .iter()
            .map(|p| int(p.get("id").unwrap_or(&Value::Null)))
            .collect();
        ids.sort();
        check!(ids == [1, 2, 3, 4], "ids: {ids:?}");
        let row = |id: i64| {
            rows.iter()
                .find(|p| int(p.get("id").unwrap_or(&Value::Null)) == id)
                .expect("entity")
        };
        check!(row(1)["name"] == "uno", "1: {:?}", row(1));
        // A date is its midnight in UTC (Milvus has no date without a time), said.
        check!(row(1)["day"] == "2024-01-31T00:00:00Z", "1: {:?}", row(1));
        check!(row(2)["day"].is_null(), "2: {:?}", row(2));
        check!(
            p.issues
                .iter()
                .any(|i| i.object.as_deref() == Some("day") && i.message.contains("medianoche")),
            "the plan doesn't say dates go at midnight: {:?}",
            p.issues
        );
        check!(row(3)["name"].is_null(), "3: {:?}", row(3));
        check!(row(2)["active"] == false, "2: {:?}", row(2));
        let f = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
        check!(f(&row(1)["price"]) == Some(12.5), "1: {:?}", row(1));
        check!(
            json_cell(&row(1)["meta"]) == serde_json::json!({"a": 1, "tags": ["x", "y"]}),
            "1: {:?}",
            row(1)
        );
        check!(
            row(1)["created"]
                .as_str()
                .is_some_and(|t| t.contains("2024-01-31") && t.contains("10:00:00")),
            "1: {:?}",
            row(1)
        );
        let want = want_vectors().into_iter().map(|(id, e, h, t)| {
            // Row 4's sparse vector, positive here.
            let t = if id == 4 {
                Some(vec![(1, 1.5), (6, 0.75)])
            } else {
                t
            };
            (id, e, h, t)
        });
        for (id, emb, half, terms) in want {
            let r = row(id as i64);
            let got = |k: &str| r.get(k).filter(|v| !v.is_null());
            let same = |a: Option<Vec<f64>>, b: &Dense| match (&a, b) {
                (Some(a), Some(b)) => close(a, b),
                (None, None) => true,
                _ => false,
            };
            check!(
                same(got("emb").and_then(dense), &emb),
                "{id}: emb {:?}",
                r.get("emb")
            );
            check!(
                same(got("half").and_then(dense), &half),
                "{id}: half {:?}",
                r.get("half")
            );
            let t = got("terms").and_then(mv_sparse);
            check!(t == terms, "{id}: terms {t:?}, want {terms:?}");
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

/// Milvus → pgvector: the collection migrated above goes back into a new database, and the
/// rows, the dense vectors and the sparse ones (positions back from 0 to 1) are the source's.
/// Milvus keeps no dimension for a sparse vector: the new column takes the one of the highest
/// position in the data (9, from 0: `sparsevec(10)`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-milvus"]
async fn vector_live_migration_moves_a_milvus_collection_back_into_pgvector() {
    let clean = || async {
        pg_db_drop(MV_DB).await?;
        pg_db_drop(MV_BACK_DB).await?;
        mv_drop(MV).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_mv_source().await?;
        pg_into_milvus("mv-there").await?;
        pg_db(MV_BACK_DB).await?;
        let e = env(
            "mv-back",
            &[("src", &milvus()), ("tgt", &pgvector(MV_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("default", MV, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(
            &e,
            "mv-back",
            plan_args("default", MV, "postgres"),
            MV_BACK_DB,
        )
        .await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        let terms = pg_type(MV_BACK_DB, MV, "terms").await?;
        check!(terms == "sparsevec(10)", "terms is {terms}");
        let q = |created: &str| {
            format!(
                "SELECT id, name, price::float8, active, {created}, meta::text, emb::text, \
                 half::text, terms::text FROM {MV} ORDER BY id"
            )
        };
        let want = rows(&pgvector(MV_DB), &q("created::text")).await?;
        let got = rows(&pgvector(MV_BACK_DB), &q("created::timestamp::text")).await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = int(&w[0]);
            check!(int(&g[0]) == id, "ids: {got:?}");
            check!(g[1] == w[1], "{id}: name {:?} / {:?}", g[1], w[1]);
            let f = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
            check!(f(&g[2]) == f(&w[2]), "{id}: price {:?} / {:?}", g[2], w[2]);
            check!(g[3] == w[3], "{id}: active {:?} / {:?}", g[3], w[3]);
            check!(g[4] == w[4], "{id}: created {:?} / {:?}", g[4], w[4]);
            check!(
                json_cell(&g[5]) == json_cell(&w[5]),
                "{id}: meta {:?} / {:?}",
                g[5],
                w[5]
            );
            for (k, name) in [(6, "emb"), (7, "half")] {
                let (a, b) = (dense(&g[k]), dense(&w[k]));
                check!(
                    match (&a, &b) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "{id}: {name} {:?} / {:?}",
                    g[k],
                    w[k]
                );
            }
            let (a, b) = (sparse_pairs(&g[8]), sparse_pairs(&w[8]));
            check!(
                a.as_ref().map(|s| &s.0) == b.as_ref().map(|s| &s.0),
                "{id}: terms {:?} / {:?}",
                g[8],
                w[8]
            );
            check!(
                a.as_ref().is_none_or(|s| s.1 == Some(10)),
                "{id}: terms {:?} hasn't the column's 10 dimensions",
                g[8]
            );
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

/// Milvus → Qdrant: the collection migrated above goes on into Qdrant, its sparse vectors
/// (Milvus's `{"0": 0.5}`) as Qdrant's, indices from 0, and its dense vectors as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector, dbine-test-milvus and dbine-test-qdrant"]
async fn vector_live_migration_moves_a_milvus_collection_into_qdrant() {
    let clean = || async {
        pg_db_drop(MV_DB).await?;
        mv_drop(MV).await?;
        qd_drop(MV).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_mv_source().await?;
        pg_into_milvus("mv-qd-there").await?;
        let e = env("mv-qd", &[("src", &milvus()), ("tgt", &qdrant())]);
        let p = plan(&e.state, &plan_args("default", MV, "qdrant"))
            .await
            .map_err(|e| e.to_string())?;
        println!("qdrant plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(&e, "mv-qd", plan_args("default", MV, "qdrant"), "").await?;
        println!("qdrant run: {:?}", r.notes);
        let points = qd_rows(&format!(
            "POST /collections/{MV}/points/scroll\n{{\"limit\": 100, \"with_payload\": true, \"with_vector\": true}}"
        ))
        .await?;
        println!("points: {points:?}");
        let mut ids: Vec<i64> = points
            .iter()
            .map(|p| int(p.get("id").unwrap_or(&Value::Null)))
            .collect();
        ids.sort();
        check!(ids == [1, 2, 3, 4], "point ids: {ids:?}");
        for (id, emb, _, terms) in want_vectors() {
            let p = points
                .iter()
                .find(|p| int(p.get("id").unwrap_or(&Value::Null)) == id as i64)
                .ok_or("point")?;
            let terms = if id == 4 {
                Some(vec![(1, 1.5), (6, 0.75)])
            } else {
                terms
            };
            let got = |k: &str| p.get(k).filter(|v| !v.is_null());
            let t = got("terms").and_then(sparse_pairs).map(|(p, _)| p);
            check!(t == terms, "{id}: terms {t:?}, want {terms:?}");
            let e = got("emb").and_then(dense);
            check!(
                match (&e, &emb) {
                    (Some(a), Some(b)) => close(a, b),
                    (None, None) => true,
                    _ => false,
                },
                "{id}: emb {e:?}, want {emb:?}"
            );
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Ahnlich: an entry is its vector ------------------------------------------------------------

const AH: &str = "zz_migvec_ahnlich";
const AH_DB: &str = "dbine_e2e_migvec_ahnlich";
const AH_BACK_DB: &str = "dbine_e2e_migvec_ahnlich_back";
const AH_COLUMNS: &str = "id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
    created timestamp, meta jsonb, emb vector(4) NOT NULL, half halfvec(3)";

fn ahnlich() -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich".into(),
        host: env_or("DBINE_TEST_AHNLICH_URL", "127.0.0.1:25080"),
        ..Default::default()
    };
    // The test server has no authentication, and so no TLS.
    c.options.insert("tls".into(), "false".into());
    c
}

/// The first result of an Ahnlich command, each row as its values by column name.
async fn ah_rows(text: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(&ahnlich(), text).await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

async fn ah_drop(store: &str) -> Res<()> {
    sql(&ahnlich(), &format!("DROPSTORE {store} IF EXISTS"))
        .await
        .map(|_| ())
}

/// The source: a pgvector table with an HNSW cosine index (its `m` and `ef_construction`) on
/// its vector, a plain index on `name`, an integer key and a second, half-precision vector.
async fn pg_ah_source() -> Res<()> {
    pg_db(AH_DB).await?;
    sql(
        &pgvector(AH_DB),
        &format!(
            "CREATE TABLE {AH} ({AH_COLUMNS}); \
             CREATE INDEX {AH}_emb ON {AH} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {AH}_name ON {AH} (name); \
             INSERT INTO {AH} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', '[0.1,0.2,0.3,0.4]', '[1,2,3]'), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]')"
        ),
    )
    .await
    .map(|_| ())
}

/// Migrates the source table into Ahnlich through the migration's code; its plan.
async fn pg_into_ahnlich(tag: &str) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(AH_DB)), ("tgt", &ahnlich())]);
    let p = plan(&e.state, &plan_args(AH_DB, AH, "ahnlich"))
        .await
        .map_err(|e| e.to_string())?;
    println!("ahnlich plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(AH_DB, AH, "ahnlich"), "").await?;
    println!(
        "ahnlich run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// pgvector → Ahnlich: the indexed vector is each entry's key (`emb` renamed `key`), its HNSW
/// keeps its distance and settings; the integer key, the other columns and the second vector are
/// the entry's text fields, the old key and `name` with a predicate index. The plan says what
/// changed: the key, the second vector, the values as text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-ahnlich"]
async fn vector_live_migration_moves_a_pgvector_table_into_ahnlich() {
    let clean = || async {
        pg_db_drop(AH_DB).await?;
        ah_drop(AH).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_ah_source().await?;
        let p = pg_into_ahnlich("ah").await?;
        let says = |code: IssueCode, object: Option<&str>, text: &str| {
            p.issues.iter().any(|i| {
                i.code == code
                    && (object.is_none() || i.object.as_deref() == object)
                    && i.message.contains(text)
            })
        };
        check!(
            says(IssueCode::IdentifierRenamed, Some("emb"), "«key»"),
            "emb → key: {:?}",
            p.issues
        );
        check!(
            says(IssueCode::PrimaryKeyDropped, None, "(id)"),
            "the key: {:?}",
            p.issues
        );
        check!(
            says(IssueCode::TypeApproximated, Some("half"), "un solo vector"),
            "half: {:?}",
            p.issues
        );
        check!(
            says(IssueCode::TypeChanged, Some("price"), "texto"),
            "price: {:?}",
            p.issues
        );

        // The store: its dimension, predicates and HNSW.
        let info = ah_rows(&format!("GETSTORE {AH}")).await?;
        let info = info.first().ok_or("no store")?;
        println!("store: {info:?}");
        check!(info["dimension"] == 4, "dimension: {info:?}");
        check!(info["len"] == 4, "entries: {info:?}");
        let preds = info["predicate_indices"].as_str().unwrap_or_default();
        check!(
            preds.contains("id") && preds.contains("name"),
            "predicates: {preds}"
        );
        let algos = info["non_linear_indices"].as_str().unwrap_or_default();
        check!(
            algos.contains("hnsw")
                && algos.contains("cosine")
                && algos.contains("ef_construction: 80")
                && algos.contains("maximum_connections: 24"),
            "hnsw: {algos}"
        );

        // The entries: the vector as the key, the rest as text, a NULL left out.
        let entries = ah_rows(&format!("LISTSTOREENTRIES {AH} LIMIT 100")).await?;
        println!("entries: {entries:?}");
        check!(entries.len() == 4, "entries: {entries:?}");
        let entry = |id: &str| {
            entries
                .iter()
                .find(|e| e.get("id").and_then(Value::as_str) == Some(id))
                .ok_or(format!("no entry with id {id}: {entries:?}"))
        };
        let one = entry("1")?;
        check!(one["key"] == "[1,0,0,0]", "key: {one:?}");
        check!(
            one["name"] == "uno" && one["active"] == "true",
            "fields: {one:?}"
        );
        check!(
            one["price"].as_str().and_then(|p| p.parse::<f64>().ok()) == Some(12.5),
            "price: {one:?}"
        );
        check!(one["created"] == "2024-01-31 10:00:00", "created: {one:?}");
        check!(
            json_cell(&one["meta"]) == serde_json::json!({"a": 1, "tags": ["x", "y"]}),
            "meta: {one:?}"
        );
        check!(
            dense(&one["half"]).is_some_and(|h| close(&h, &[0.5, 0.25, 1.0])),
            "half: {one:?}"
        );
        let two = entry("2")?;
        check!(two["key"] == "[0,0.6,0,0.8]", "key: {two:?}");
        check!(
            two.get("price").is_none_or(Value::is_null)
                && two.get("half").is_none_or(Value::is_null),
            "a NULL is no field: {two:?}"
        );
        // The old key finds its entry; the key finds it by its numbers.
        let by_id = ah_rows(&format!("GETPRED (id = 3) IN {AH}")).await?;
        check!(
            by_id.len() == 1 && by_id[0]["key"] == "[0.1,0.2,0.3,0.4]",
            "by id: {by_id:?}"
        );
        let near = ah_rows(&format!(
            "GETSIMN 1 WITH [0.5, -0.5, 0.5, 0.5] USING hnsw IN {AH}"
        ))
        .await?;
        check!(
            near.first().and_then(|e| e.get("id")) == Some(&Value::from("4")),
            "near: {near:?}"
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

/// Ahnlich → pgvector: the store migrated above goes back into a new database: the key is a
/// `vector(4)` primary key, the fields text, the HNSW an HNSW cosine index; every entry is a
/// row with the source's values.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-ahnlich"]
async fn vector_live_migration_moves_an_ahnlich_store_back_into_pgvector() {
    let clean = || async {
        pg_db_drop(AH_DB).await?;
        pg_db_drop(AH_BACK_DB).await?;
        ah_drop(AH).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_ah_source().await?;
        pg_into_ahnlich("ah-there").await?;
        pg_db(AH_BACK_DB).await?;
        let e = env(
            "ah-back",
            &[("src", &ahnlich()), ("tgt", &pgvector(AH_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", AH, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(&e, "ah-back", plan_args("", AH, "postgres"), AH_BACK_DB).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        let key = pg_type(AH_BACK_DB, AH, "key").await?;
        check!(key == "vector(4)", "key is {key}");
        let pk = rows(
            &pgvector(AH_BACK_DB),
            &format!(
                "SELECT a.attname FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid \
                 AND a.attnum = ANY(i.indkey) WHERE i.indrelid = '{AH}'::regclass AND i.indisprimary"
            ),
        )
        .await?;
        check!(pk == [vec![Value::from("key")]], "primary key: {pk:?}");
        let idx = rows(
            &pgvector(AH_BACK_DB),
            &format!("SELECT indexdef FROM pg_indexes WHERE tablename = '{AH}' AND indexdef LIKE '%hnsw%'"),
        )
        .await?;
        check!(
            idx.iter().any(|r| r[0]
                .as_str()
                .is_some_and(|d| d.contains("vector_cosine_ops"))),
            "hnsw cosine: {idx:?}"
        );
        let got = rows(
            &pgvector(AH_BACK_DB),
            // Ahnlich keeps no types: `created` comes back as the text the source's read wrote
            // (microseconds when it has a fraction), the same timestamp.
            &format!(
                "SELECT id, name, price, active, created::timestamp::text, meta, key::text, half FROM {AH} ORDER BY id"
            ),
        )
        .await?;
        println!("back: {got:?}");
        let want = rows(
            &pgvector(AH_DB),
            &format!(
                "SELECT id::text, name, price::text, active::text, created::text, meta::text, emb::text, half::text \
                 FROM {AH} ORDER BY id"
            ),
        )
        .await?;
        check!(got.len() == 4, "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            check!(g[0] == w[0], "id {:?} / {:?}", g[0], w[0]);
            check!(g[1] == w[1], "name {:?} / {:?}", g[1], w[1]);
            let f = |v: &Value| v.as_str().and_then(|s| s.parse::<f64>().ok());
            check!(f(&g[2]) == f(&w[2]), "price {:?} / {:?}", g[2], w[2]);
            check!(g[3] == w[3], "active {:?} / {:?}", g[3], w[3]);
            check!(g[4] == w[4], "created {:?} / {:?}", g[4], w[4]);
            check!(
                json_cell(&g[5]) == json_cell(&w[5]),
                "meta {:?} / {:?}",
                g[5],
                w[5]
            );
            let (a, b) = (dense(&g[6]), dense(&w[6]));
            check!(
                a.zip(b).is_some_and(|(a, b)| close(&a, &b)),
                "key {:?} / {:?}",
                g[6],
                w[6]
            );
            let (a, b) = (dense(&g[7]), dense(&w[7]));
            check!(
                match (&a, &b) {
                    (Some(a), Some(b)) => close(a, b),
                    (None, None) => true,
                    _ => false,
                },
                "half {:?} / {:?}",
                g[7],
                w[7]
            );
        }
        // The vector key finds its row by its numbers, as Ahnlich found its entry.
        let by_key = rows(
            &pgvector(AH_BACK_DB),
            &format!("SELECT id FROM {AH} WHERE key = '[0.1,0.2,0.3,0.4]'"),
        )
        .await?;
        check!(by_key == [vec![Value::from("3")]], "by key: {by_key:?}");
        Ok(())
    };
    guarded(body, clean()).await;
}

/// A key vector the source lets be NULL: the plan warns that a row without one can't be an
/// entry, and the copy stops at it, with its row, instead of leaving it out unsaid.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-ahnlich"]
async fn vector_live_migration_into_ahnlich_stops_at_a_row_without_its_vector() {
    const T: &str = "zz_migvec_ahnlich_null";
    const DB: &str = "dbine_e2e_migvec_ahnlich_null";
    let clean = || async {
        pg_db_drop(DB).await?;
        ah_drop(T).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_db(DB).await?;
        sql(
            &pgvector(DB),
            &format!(
                "CREATE TABLE {T} (id int PRIMARY KEY, emb vector(2)); \
                 INSERT INTO {T} VALUES (1, '[1,0]'), (2, NULL), (3, '[0,1]')"
            ),
        )
        .await?;
        let e = env("ah-null", &[("src", &pgvector(DB)), ("tgt", &ahnlich())]);
        let p = plan(&e.state, &plan_args(DB, T, "ahnlich"))
            .await
            .map_err(|e| e.to_string())?;
        check!(
            p.issues
                .iter()
                .any(|i| i.code == IssueCode::NullabilityChanged
                    && i.object.as_deref() == Some("emb")
                    && i.message.contains("sin vector")),
            "the plan doesn't warn: {:?}",
            p.issues
        );
        let args = RunArgs {
            migration_id: "ah-null".into(),
            plan: plan_args(DB, T, "ahnlich"),
            target_connection_id: "tgt".into(),
            target_database: String::new(),
            transfer: TransferOptions {
                parallel: Some(1),
                order: None,
                commit_rows: None,
            },
        };
        let r = run_migration(&e.state, &e.runs, args, Arc::new(|_| {}))
            .await
            .map_err(|e| e.to_string())?;
        println!(
            "run: {} {:?} {:?}",
            r.status,
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        check!(
            r.status != "done",
            "a row without its vector was left out unsaid: {}",
            r.status
        );
        check!(
            r.tables.iter().any(|t| t
                .error
                .as_deref()
                .is_some_and(|e| e.contains("falta el vector"))),
            "the error doesn't say why: {:?}",
            r.tables.iter().map(|t| &t.error).collect::<Vec<_>>()
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Ahnlich's AI proxy: a text column is what its model embeds -------------------------------

fn ahnlich_ai() -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "ahnlich-ai".into(),
        host: env_or("DBINE_TEST_AHNLICH_AI_URL", "127.0.0.1:25081"),
        ..Default::default()
    };
    c.options.insert("tls".into(), "false".into());
    c
}

/// PostgreSQL → the AI proxy and back, through the migration: the text column is the store's
/// key, which the model embeds (a search by meaning finds it); the integer key and the rest are
/// fields; back in PostgreSQL the key is a text primary key and every row comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-ahnlich-ai"]
async fn vector_live_migration_moves_texts_through_the_ahnlich_ai_proxy() {
    const T: &str = "zz_migai";
    const DB: &str = "dbine_e2e_migai";
    const BACK: &str = "dbine_e2e_migai_back";
    let clean = || async {
        pg_db_drop(DB).await?;
        pg_db_drop(BACK).await?;
        sql(&ahnlich_ai(), &format!("DROPSTORE {T} IF EXISTS"))
            .await
            .map(|_| ())
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_db(DB).await?;
        sql(
            &pgvector(DB),
            &format!(
                "CREATE TABLE {T} (id int PRIMARY KEY, body text NOT NULL, lang char(2), n int); \
                 CREATE INDEX {T}_lang ON {T} (lang); \
                 INSERT INTO {T} VALUES (1, 'the dog barks at the mailman', 'en', 10), \
                 (2, 'stock prices fell sharply today', 'en', NULL), (3, 'el gato duerme', 'es', 30)"
            ),
        )
        .await?;
        let e = env("ai-in", &[("src", &pgvector(DB)), ("tgt", &ahnlich_ai())]);
        let p = plan(&e.state, &plan_args(DB, T, "ahnlich-ai"))
            .await
            .map_err(|e| e.to_string())?;
        println!("ai plan:\n{}\nissues: {:?}", p.script, p.issues);
        check!(
            p.issues
                .iter()
                .any(|i| i.object.as_deref() == Some("body") && i.message.contains("«key»")),
            "body → key: {:?}",
            p.issues
        );
        migrate(&e, "ai-in", plan_args(DB, T, "ahnlich-ai"), "").await?;
        let out = sql(
            &ahnlich_ai(),
            &format!("GETSIMN 1 WITH [falling share prices] USING cosinesimilarity IN {T}"),
        )
        .await?;
        let r = &out.results[0];
        check!(
            r.rows.len() == 1 && r.rows[0][0] == "stock prices fell sharply today",
            "search: {:?}",
            r.rows
        );
        let id = r
            .columns
            .iter()
            .position(|c| c.name == "id")
            .ok_or("no id field")?;
        check!(r.rows[0][id] == "2", "the old key as a field: {:?}", r.rows);
        let info = sql(&ahnlich_ai(), &format!("GETSTORE {T}")).await?;
        let preds = info.results[0].rows[0][6]
            .as_str()
            .unwrap_or_default()
            .to_string();
        check!(
            preds.contains("id") && preds.contains("lang"),
            "predicates: {preds}"
        );

        // And back into PostgreSQL.
        pg_db(BACK).await?;
        let e = env(
            "ai-back",
            &[("src", &ahnlich_ai()), ("tgt", &pgvector(BACK))],
        );
        migrate(&e, "ai-back", plan_args("", T, "postgres"), BACK).await?;
        let key = pg_type(BACK, T, "key").await?;
        check!(key == "text", "key is {key}");
        let got = rows(
            &pgvector(BACK),
            &format!("SELECT key, id, lang, n FROM {T} ORDER BY id"),
        )
        .await?;
        println!("back: {got:?}");
        check!(got.len() == 3, "rows: {got:?}");
        check!(
            got[0][0] == "the dog barks at the mailman" && got[0][1] == "1" && got[0][3] == "10",
            "row 1: {:?}",
            got[0]
        );
        check!(got[1][3].is_null(), "a NULL stays NULL: {:?}", got[1]);
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Weaviate: a pgvector table into a collection, and back ------------------------------------------

const WV: &str = "zz_migvec_wv";
/// The collection the table becomes: Weaviate writes a collection's name with a capital.
const WV_CLASS: &str = "Zz_migvec_wv";
const WV_DB: &str = "dbine_e2e_migvec_wv";
const WV_BACK_DB: &str = "dbine_e2e_migvec_wvback";

fn weaviate() -> ConnectionConfig {
    let mut c = ConnectionConfig {
        driver: "weaviate".into(),
        host: env_or("DBINE_TEST_WEAVIATE_URL", "http://127.0.0.1:25067"),
        ..Default::default()
    };
    // The reads go through its gRPC API (`DBINE_TEST_WEAVIATE_GRPC_PORT`).
    c.options.insert(
        "grpc_port".into(),
        env_or("DBINE_TEST_WEAVIATE_GRPC_PORT", "25068"),
    );
    c
}

/// The first result of a Weaviate request or search, each row as its values by column.
async fn wv_rows(text: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(&weaviate(), text).await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// Drops the collection when it's there.
async fn wv_drop() -> Res<()> {
    let classes = wv_rows("GET /v1/schema").await?;
    if classes
        .iter()
        .any(|c| c.get("class").and_then(Value::as_str) == Some(WV_CLASS))
    {
        sql(&weaviate(), &format!("DELETE /v1/schema/{WV_CLASS}")).await?;
    }
    Ok(())
}

/// The source: an integer key (not a UUID: each object gets a new one), the usual columns, an
/// HNSW cosine index with its settings on `emb`, a half-precision vector without an index and a
/// sparse one (Weaviate has none: its text).
async fn pg_wv_source() -> Res<()> {
    pg_db(WV_DB).await?;
    sql(
        &pgvector(WV_DB),
        &format!(
            "CREATE TABLE {WV} (id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
             created timestamp, meta jsonb, emb vector(4), half halfvec(3), terms sparsevec(10)); \
             CREATE INDEX {WV}_emb ON {WV} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {WV}_price ON {WV} (price); \
             INSERT INTO {WV} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]', '{{1:0.5,3:0.25}}/10'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL, '{{10:1}}/10'), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', NULL, '[1,2,3]', NULL), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]', \
              '{{2:-1.5,7:0.75}}/10')"
        ),
    )
    .await
    .map(|_| ())
}

/// Migrates the source table into Weaviate through the migration's code; its plan.
async fn pg_into_weaviate(tag: &str) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(WV_DB)), ("tgt", &weaviate())]);
    let p = plan(&e.state, &plan_args(WV_DB, WV, "weaviate"))
        .await
        .map_err(|e| e.to_string())?;
    println!("weaviate plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(WV_DB, WV, "weaviate"), "").await?;
    println!(
        "weaviate run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// The objects of the collection, by their `source_id`.
async fn wv_objects() -> Res<Vec<serde_json::Map<String, Value>>> {
    let mut all = wv_rows(&format!(
        "GET /v1/objects?class={WV_CLASS}&limit=100&include=vector"
    ))
    .await?;
    all.sort_by_key(|o| int(o.get("source_id").unwrap_or(&Value::Null)));
    Ok(all)
}

/// pgvector → Weaviate: a collection with a capital; the integer key a property (`source_id`:
/// Weaviate reserves `id` and identifies objects by UUID, each a new one, as the plan says); the
/// columns as typed properties (the JSON and the sparse vector as their text, a timestamp as an
/// RFC 3339 date in UTC); the vectors as named vectors, `emb` with its index's settings and
/// `half`, without one, with l2-squared, as the plan says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-weaviate"]
async fn vector_live_migration_moves_a_pgvector_table_into_weaviate() {
    let clean = || async {
        pg_db_drop(WV_DB).await?;
        wv_drop().await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_wv_source().await?;
        let p = pg_into_weaviate("wv").await?;
        check!(
            issues_of(&p, IssueCode::PrimaryKeyDropped)
                .iter()
                .any(|i| i.message.contains("UUID")),
            "the plan doesn't say each object gets a new UUID: {:?}",
            p.issues
        );
        check!(
            issues_of(&p, IssueCode::IndexChanged)
                .iter()
                .any(|i| i.object.as_deref() == Some("half") && i.message.contains("l2-squared")),
            "the plan doesn't say half gets l2-squared: {:?}",
            p.issues
        );

        // The collection: its properties and vectors.
        let schema = sql(&weaviate(), &format!("GET /v1/schema/{WV_CLASS}")).await?;
        let r = schema.results.first().ok_or("no schema")?;
        println!("schema: {:?} {:?}", r.columns, r.rows);
        let class: Value = {
            let mut s = open(&weaviate()).await?;
            let def = s
                .definition(&ObjectRef {
                    kind: kinds::COLLECTION.into(),
                    schema: None,
                    name: WV_CLASS.into(),
                })
                .await
                .map_err(|e| e.to_string())?
                .ok_or("no definition")?;
            serde_json::from_str(def.split_once('\n').ok_or("no body")?.1)
                .map_err(|e| e.to_string())?
        };
        let prop = |n: &str| {
            class["properties"]
                .as_array()
                .and_then(|ps| ps.iter().find(|p| p["name"] == n))
                .map(|p| p["dataType"].clone())
        };
        for (name, ty) in [
            ("source_id", "int"),
            ("name", "text"),
            ("price", "number"),
            ("active", "boolean"),
            ("created", "date"),
            ("meta", "text"),
            ("terms", "text"),
        ] {
            check!(
                prop(name) == Some(serde_json::json!([ty])),
                "{name}: {:?} in {class}",
                prop(name)
            );
        }
        check!(
            prop("price").is_some()
                && class["properties"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["name"] == "price" && p["indexRangeFilters"] == true),
            "price's index isn't a range one: {class}"
        );
        let vc = &class["vectorConfig"];
        check!(vc["emb"]["vectorIndexType"] == "hnsw", "emb: {vc}");
        check!(
            vc["emb"]["vectorIndexConfig"]["distance"] == "cosine",
            "emb: {vc}"
        );
        check!(
            vc["emb"]["vectorIndexConfig"]["maxConnections"] == 24,
            "emb: {vc}"
        );
        check!(
            vc["emb"]["vectorIndexConfig"]["efConstruction"] == 80,
            "emb: {vc}"
        );
        check!(
            vc["half"]["vectorIndexConfig"]["distance"] == "l2-squared",
            "half: {vc}"
        );

        // The objects.
        let objects = wv_objects().await?;
        println!("objects: {objects:?}");
        let ids: Vec<i64> = objects
            .iter()
            .map(|o| int(o.get("source_id").unwrap_or(&Value::Null)))
            .collect();
        check!(ids == [1, 2, 3, 4], "source ids: {ids:?}");
        check!(
            objects.iter().all(|o| o
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|i| uuid::Uuid::parse_str(i).is_ok())),
            "ids aren't UUIDs: {objects:?}"
        );
        let o = |i: usize| &objects[i];
        let get = |i: usize, k: &str| o(i).get(k).cloned().unwrap_or(Value::Null);
        check!(get(0, "name") == "uno", "name: {:?}", get(0, "name"));
        check!(
            get(0, "price").as_f64() == Some(12.5),
            "price: {:?}",
            get(0, "price")
        );
        check!(get(0, "active") == true, "active: {:?}", get(0, "active"));
        check!(
            get(0, "created")
                .as_str()
                .is_some_and(|d| d.starts_with("2024-01-31T10:00:00")),
            "created: {:?}",
            get(0, "created")
        );
        check!(
            json_cell(&get(0, "meta")) == serde_json::json!({"a": 1, "tags": ["x", "y"]}),
            "meta: {:?}",
            get(0, "meta")
        );
        check!(
            get(1, "price").is_null() && get(1, "created").is_null(),
            "nulls: {:?}",
            o(1)
        );
        check!(
            get(0, "terms")
                .as_str()
                .is_some_and(|t| t.contains("1:0.5")),
            "terms: {:?}",
            get(0, "terms")
        );
        for (i, emb, half) in [
            (
                0,
                Some(vec![1.0, 0.0, 0.0, 0.0]),
                Some(vec![0.5, 0.25, 1.0]),
            ),
            (1, Some(vec![0.0, 0.6, 0.0, 0.8]), None),
            (2, None, Some(vec![1.0, 2.0, 3.0])),
            (
                3,
                Some(vec![0.5, -0.5, 0.5, 0.5]),
                Some(vec![0.0, 0.0, 0.0]),
            ),
        ] {
            for (k, want) in [("emb", emb), ("half", half)] {
                let got = o(i).get(k).filter(|v| !v.is_null()).and_then(dense);
                check!(
                    match (&got, &want) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "object {}: {k} {got:?}, want {want:?}",
                    i + 1
                );
            }
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

/// Weaviate → pgvector: the collection migrated above goes back into a new database, its UUID
/// the key, every row with the source's values (the integer key in `source_id`, the JSON and the
/// sparse vector as their text, the dense vectors as they were) and the references, if there
/// were any, as their beacons.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-weaviate"]
async fn vector_live_migration_moves_a_weaviate_collection_back_into_pgvector() {
    let clean = || async {
        pg_db_drop(WV_DB).await?;
        pg_db_drop(WV_BACK_DB).await?;
        wv_drop().await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_wv_source().await?;
        pg_into_weaviate("wv-there").await?;
        pg_db(WV_BACK_DB).await?;
        let e = env(
            "wv-back",
            &[("src", &weaviate()), ("tgt", &pgvector(WV_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", WV_CLASS, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(
            &e,
            "wv-back",
            plan_args("", WV_CLASS, "postgres"),
            WV_BACK_DB,
        )
        .await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        // PostgreSQL keeps the collection's mixed-case name, quoted.
        let table = format!("\"{WV_CLASS}\"");
        for (column, want) in [
            ("id", "uuid"),
            ("source_id", "bigint"),
            ("emb", "vector(4)"),
            ("half", "vector(3)"),
        ] {
            let got = pg_type(WV_BACK_DB, &table, column).await?;
            check!(got == want, "{column} is {got}, want {want}");
        }
        let want = rows(
            &pgvector(WV_DB),
            &format!(
                "SELECT id, name, price::float8, active, created, meta::text, emb::text, half::vector::text, \
                 terms::text FROM {WV} ORDER BY id"
            ),
        )
        .await?;
        let got = rows(
            &pgvector(WV_BACK_DB),
            &format!(
                "SELECT source_id, name, price, active, created::timestamp, meta, emb::text, half::text, terms \
                 FROM {table} ORDER BY source_id"
            ),
        )
        .await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = int(&w[0]);
            check!(int(&g[0]) == id, "ids: {got:?}");
            check!(g[1] == w[1], "{id}: name {:?} / {:?}", g[1], w[1]);
            let f = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
            check!(f(&g[2]) == f(&w[2]), "{id}: price {:?} / {:?}", g[2], w[2]);
            check!(g[3] == w[3], "{id}: active {:?} / {:?}", g[3], w[3]);
            check!(g[4] == w[4], "{id}: created {:?} / {:?}", g[4], w[4]);
            check!(
                json_cell(&g[5]) == json_cell(&w[5]),
                "{id}: meta {:?} / {:?}",
                g[5],
                w[5]
            );
            for (k, name) in [(6, "emb"), (7, "half")] {
                let (a, b) = (dense(&g[k]), dense(&w[k]));
                check!(
                    match (&a, &b) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "{id}: {name} {:?} / {:?}",
                    g[k],
                    w[k]
                );
            }
            check!(g[8] == w[8], "{id}: terms {:?} / {:?}", g[8], w[8]);
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

// -- Faiss: a pgvector table into a folder of Faiss indexes, and back -----------------------------

const FS: &str = "zz_migvec_fs";
const FS_DB: &str = "dbine_e2e_migvec_fs";
const FS_BACK_DB: &str = "dbine_e2e_migvec_fsback";
/// The source table's columns: a vector with an HNSW cosine index (Faiss's vector), a
/// half-precision one (a field there) and the usual payload. Every row has its vector: Faiss
/// keeps one per record.
const FS_COLUMNS: &str = "id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
    created timestamp, meta jsonb, emb vector(4), half halfvec(3)";

/// A folder of Faiss indexes under the temp dir, gone at the end; its config.
struct FaissFolder(PathBuf);

impl FaissFolder {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "dbine-migvec-faiss-{tag}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&p).unwrap();
        FaissFolder(p)
    }

    fn cfg(&self) -> ConnectionConfig {
        ConnectionConfig {
            driver: "faiss".into(),
            host: self.0.to_string_lossy().into_owned(),
            ..Default::default()
        }
    }
}

impl Drop for FaissFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn pg_fs_source() -> Res<()> {
    pg_db(FS_DB).await?;
    sql(
        &pgvector(FS_DB),
        &format!(
            "CREATE TABLE {FS} ({FS_COLUMNS}); \
             CREATE INDEX {FS}_emb ON {FS} USING hnsw (emb vector_cosine_ops) WITH (m = 24, ef_construction = 80); \
             CREATE INDEX {FS}_name ON {FS} (name); \
             INSERT INTO {FS} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5', '[1, 2]', '[0.1,0.2,0.3,0.4]', '[1,2,3]'), \
             (4, 'cuatro', 0.25, true, '1999-12-31 23:59:59', '{{}}', '[0.5,-0.5,0.5,0.5]', '[0,0,0]')"
        ),
    )
    .await
    .map(|_| ())
}

/// The records of `FS` in Faiss folder `cfg`, by id: each column's cell.
async fn fs_rows(cfg: &ConnectionConfig) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(cfg, &format!("reconstruct_n {FS} {{\"n\": 100}}")).await?;
    let r = out
        .results
        .into_iter()
        .find(|r| !r.columns.is_empty())
        .ok_or("no result")?;
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    let mut rows: Vec<serde_json::Map<String, Value>> = r
        .rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect();
    rows.sort_by_key(|m| m.get("id").map(int).unwrap_or_default());
    Ok(rows)
}

/// Migrates the source table into the Faiss folder through the migration's code; its plan.
async fn pg_into_faiss(tag: &str, folder: &FaissFolder) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(FS_DB)), ("tgt", &folder.cfg())]);
    let p = plan(&e.state, &plan_args(FS_DB, FS, "faiss"))
        .await
        .map_err(|e| e.to_string())?;
    println!("faiss plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(FS_DB, FS, "faiss"), "").await?;
    println!(
        "faiss run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// pgvector → Faiss: the indexed vector is the index's `vector` (an IDMap2 over HNSW with
/// its `m` and `ef_construction`; cosine becomes the inner product, said in the plan), the
/// key its id, every other column a field of the sidecar with its value (the half-precision
/// vector as a list). Faiss's own search finds a record by its vector afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector"]
async fn vector_live_migration_moves_a_pgvector_table_into_faiss() {
    let folder = FaissFolder::new("into");
    let clean = || async { pg_db_drop(FS_DB).await };
    clean().await.expect("clean up first");
    let body = async {
        pg_fs_source().await?;
        let p = pg_into_faiss("fs", &folder).await?;
        check!(
            issues_of(&p, IssueCode::IndexChanged)
                .iter()
                .any(|i| i.message.contains("producto interno")),
            "no note on cosine: {:?}",
            p.issues
        );
        let info = sql(&folder.cfg(), &format!("info {FS}")).await?;
        let props: Vec<(String, String)> = info.results[0]
            .rows
            .iter()
            .map(|r| {
                (
                    r[0].as_str().unwrap_or_default().to_string(),
                    r[1].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        println!("faiss index: {props:?}");
        let get = |k: &str| {
            props
                .iter()
                .find(|(p, _)| p == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        check!(
            get("factory") == "IDMap2,HNSW24,Flat",
            "factory {}",
            get("factory")
        );
        check!(
            get("metric_type") == "METRIC_INNER_PRODUCT",
            "metric {}",
            get("metric_type")
        );
        check!(
            get("hnsw.efConstruction") == "80",
            "efConstruction {}",
            get("hnsw.efConstruction")
        );
        check!(get("ntotal") == "4", "ntotal {}", get("ntotal"));
        let got = fs_rows(&folder.cfg()).await?;
        let want = rows(
            &pgvector(FS_DB),
            &format!("SELECT id, name, price::float8, active, created::text, meta, emb::text, half::text FROM {FS} ORDER BY id"),
        )
        .await?;
        println!("faiss rows: {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = int(&w[0]);
            check!(g.get("id").map(int) == Some(id), "ids: {got:?}");
            let field = |k: &str| g.get(k).cloned().unwrap_or(Value::Null);
            check!(
                field("name") == w[1],
                "{id}: name {:?} / {:?}",
                field("name"),
                w[1]
            );
            let num = |v: &Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
            check!(
                num(&field("price")) == num(&w[2]),
                "{id}: price {:?} / {:?}",
                field("price"),
                w[2]
            );
            let truth = |v: &Value| v.as_bool().or_else(|| Some(v.as_str()? == "t"));
            check!(
                truth(&field("active")) == truth(&w[3]),
                "{id}: active {:?} / {:?}",
                field("active"),
                w[3]
            );
            // Timestamps as text, without the fraction's trailing zeros.
            let ts = |v: &Value| {
                v.as_str().map(|s| {
                    let s = s.replace('T', " ");
                    if s.contains('.') {
                        s.trim_end_matches('0').trim_end_matches('.').to_string()
                    } else {
                        s
                    }
                })
            };
            check!(
                ts(&field("created")) == ts(&w[4]),
                "{id}: created {:?} / {:?}",
                field("created"),
                w[4]
            );
            check!(
                json_cell(&field("meta")) == json_cell(&w[5]),
                "{id}: meta {:?} / {:?}",
                field("meta"),
                w[5]
            );
            for (k, wk) in [("vector", 6), ("half", 7)] {
                let (a, b) = (dense(&field(k)), dense(&w[wk]));
                check!(
                    match (&a, &b) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "{id}: {k} {:?} / {:?}",
                    field(k),
                    w[wk]
                );
            }
        }
        // Faiss's own search: a record's vector finds it first.
        let s = sql(
            &folder.cfg(),
            &format!("search {FS} {{\"vector\": [0.5, -0.5, 0.5, 0.5], \"k\": 1}}"),
        )
        .await?;
        let first = s.results[0].rows.first().map(|r| int(&r[0]));
        check!(first == Some(4), "search: {:?}", s.results[0].rows);
        Ok(())
    };
    guarded(body, clean()).await;
}

/// Faiss → pgvector: the index migrated above goes back into a new database: the records, the
/// vector (as `vector`, its name in Faiss) and the fields are the source's; the HNSW comes back
/// with its `m` and `ef_construction`, searched by inner product as in Faiss.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector"]
async fn vector_live_migration_moves_a_faiss_index_back_into_pgvector() {
    let folder = FaissFolder::new("back");
    let clean = || async {
        pg_db_drop(FS_DB).await?;
        pg_db_drop(FS_BACK_DB).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_fs_source().await?;
        pg_into_faiss("fs-there", &folder).await?;
        pg_db(FS_BACK_DB).await?;
        let e = env(
            "fs-back",
            &[("src", &folder.cfg()), ("tgt", &pgvector(FS_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", FS, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(&e, "fs-back", plan_args("", FS, "postgres"), FS_BACK_DB).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        let got_type = pg_type(FS_BACK_DB, FS, "vector").await?;
        check!(got_type == "vector(4)", "vector: {got_type}");
        let want = rows(
            &pgvector(FS_DB),
            &format!("SELECT id, name, price::float8, active, emb::text FROM {FS} ORDER BY id"),
        )
        .await?;
        let got = rows(
            &pgvector(FS_BACK_DB),
            &format!("SELECT id, name, price::float8, active, vector::text FROM {FS} ORDER BY id"),
        )
        .await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        for (g, w) in got.iter().zip(&want) {
            let id = int(&w[0]);
            check!(int(&g[0]) == id, "ids: {got:?}");
            for k in 1..=3 {
                check!(g[k] == w[k], "{id}: column {k} {:?} / {:?}", g[k], w[k]);
            }
            let (a, b) = (dense(&g[4]), dense(&w[4]));
            check!(
                a.is_some()
                    && b.is_some()
                    && close(
                        a.as_deref().unwrap_or_default(),
                        b.as_deref().unwrap_or_default()
                    ),
                "{id}: vector {:?} / {:?}",
                g[4],
                w[4]
            );
        }
        let ix = rows(
            &pgvector(FS_BACK_DB),
            &format!("SELECT indexdef FROM pg_indexes WHERE tablename = '{FS}'"),
        )
        .await?;
        println!("indexes back: {ix:?}");
        check!(
            ix.iter()
                .any(|r| r[0].as_str().is_some_and(|d| d.contains("hnsw")
                    && d.contains("vector_ip_ops")
                    && d.contains("m='24'")
                    && d.contains("ef_construction='80'"))),
            "no HNSW inner product index on vector: {ix:?}"
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

// ---- HelixDB -----------------------------------------------------------------------------

const HX: &str = "dbine_it_migvec_hx";
const HX_DB: &str = "dbine_e2e_migvec_hx";
/// The source table's columns.
const HX_COLUMNS: &str = "id int PRIMARY KEY, name text, price numeric(10,2), active boolean, \
    created timestamptz, meta jsonb, emb vector(4), half halfvec(3)";

fn helixdb() -> ConnectionConfig {
    ConnectionConfig {
        driver: "helixdb".into(),
        host: env_or("DBINE_TEST_HELIXDB_URL", "http://127.0.0.1:25096"),
        ..Default::default()
    }
}

/// The first result of a HelixDB unit (Cypher, SQL or a native query), each row as its
/// values by column name.
async fn hx_rows(text: &str) -> Res<Vec<serde_json::Map<String, Value>>> {
    let out = sql(&helixdb(), text).await?;
    let Some(r) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    Ok(r.rows
        .into_iter()
        .map(|row| names.iter().cloned().zip(row).collect())
        .collect())
}

/// A native write of one entry.
fn hx_write(root: &str) -> String {
    format!(
        "POST /v2/query\n{{\"request_type\":\"write\",\"query\":{{\"write\":{{\"entries\":[{{\"query\":{{\"name\":\"w\",\"root\":{root}}}}}],\"returns\":[\"w\"]}}}}}}"
    )
}

/// Drops label `l`'s nodes and the indexes a migration makes on it.
async fn hx_drop(l: &str) -> Res<()> {
    sql(
        &helixdb(),
        &hx_write(&format!(
            "{{\"drop\":{{\"input\":{{\"nodes_where\":{{\"predicate\":{{\"eq\":{{\"left\":{{\"property\":\"$label\"}},\"right\":{{\"constant\":{{\"string\":\"{l}\"}}}}}}}}}}}}}}}}"
        )),
    )
    .await?;
    for spec in [
        format!("{{\"node_vector\":{{\"label\":\"{l}\",\"property\":\"emb\",\"dimension\":4,\"metric\":\"cosine\"}}}}"),
        format!("{{\"node_vector\":{{\"label\":\"{l}\",\"property\":\"half\",\"dimension\":3,\"metric\":\"euclidean\"}}}}"),
        format!("{{\"node_equality\":{{\"label\":\"{l}\",\"property\":\"id\",\"unique\":true}}}}"),
        format!("{{\"node_equality\":{{\"label\":\"{l}\",\"property\":\"name\",\"unique\":false}}}}"),
    ] {
        // Not there: `index_not_found`, which is fine.
        let _ = sql(&helixdb(), &hx_write(&format!("{{\"drop_index\":{{\"spec\":{spec}}}}}"))).await;
    }
    Ok(())
}

/// The source: a pgvector table with an HNSW cosine index (with its `m`) on `emb`, a
/// half-precision vector without an index and a plain index on `name`.
async fn pg_hx_source() -> Res<()> {
    pg_db(HX_DB).await?;
    sql(
        &pgvector(HX_DB),
        &format!(
            "CREATE TABLE {HX} ({HX_COLUMNS}); \
             CREATE INDEX {HX}_emb ON {HX} USING hnsw (emb vector_cosine_ops) WITH (m = 24); \
             CREATE INDEX {HX}_name ON {HX} (name); \
             INSERT INTO {HX} VALUES \
             (1, 'uno', 12.50, true, '2024-01-31 10:00:00+00', '{{\"a\": 1, \"tags\": [\"x\", \"y\"]}}', \
              '[1,0,0,0]', '[0.5,0.25,1]'), \
             (2, 'dos', NULL, false, NULL, NULL, '[0,0.6,0,0.8]', NULL), \
             (3, NULL, 3, NULL, '2023-06-01 00:00:00.5+00', '[1, 2]', NULL, '[1,2,3]')"
        ),
    )
    .await
    .map(|_| ())
}

/// Migrates the source table into HelixDB through the migration's code; its plan.
async fn pg_into_helixdb(tag: &str) -> Res<MigrationPlan> {
    let e = env(tag, &[("src", &pgvector(HX_DB)), ("tgt", &helixdb())]);
    let p = plan(&e.state, &plan_args(HX_DB, HX, "helixdb"))
        .await
        .map_err(|e| e.to_string())?;
    println!("helixdb plan:\n{}\nissues: {:?}", p.script, p.issues);
    let r = migrate(&e, tag, plan_args(HX_DB, HX, "helixdb"), "").await?;
    println!(
        "helixdb run: {:?} {:?}",
        r.tables
            .iter()
            .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
            .collect::<Vec<_>>(),
        r.notes
    );
    check!(
        !r.notes.iter().any(|n| n.contains("no se copian")),
        "columns left out: {:?}",
        r.notes
    );
    Ok(p)
}

/// pgvector → HelixDB: the table becomes a node label, every row a node with the source's
/// values (the key `id` a property with a unique index, the timestamps HelixDB date-times,
/// JSON nested), `emb` keeps its cosine index (HelixDB's fixed m, said) and `half`, which had
/// none, gets a Euclidean one (said).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-helixdb"]
async fn vector_live_migration_moves_a_pgvector_table_into_helixdb() {
    let clean = || async {
        pg_db_drop(HX_DB).await?;
        hx_drop(HX).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_hx_source().await?;
        let p = pg_into_helixdb("hx").await?;
        check!(
            p.issues.iter().any(|i| i.message.contains("m en 16")),
            "the plan doesn't say HelixDB fixes m: {:?}",
            p.issues
        );
        check!(
            p.issues
                .iter()
                .any(|i| i.object.as_deref() == Some("half") && i.message.contains("euclidiano")),
            "the plan doesn't say half gets a Euclidean index: {:?}",
            p.issues
        );
        // The label's columns: the vectors marked once their indexes are up.
        let mut cols = Vec::new();
        for _ in 0..100 {
            let mut s = open(&helixdb()).await?;
            cols = s
                .columns(&dbine_driver::ObjectRef {
                    kind: "label".into(),
                    schema: None,
                    name: HX.into(),
                })
                .await
                .map_err(|e| e.to_string())?;
            if cols
                .iter()
                .filter(|c| c.data_type.starts_with("vector("))
                .count()
                == 2
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        let ty = |c: &str| {
            cols.iter()
                .find(|x| x.name == c)
                .map(|x| x.data_type.clone())
        };
        check!(ty("emb").as_deref() == Some("vector(4)"), "emb: {cols:?}");
        check!(ty("half").as_deref() == Some("vector(3)"), "half: {cols:?}");
        check!(
            ty("created").as_deref() == Some("date_time"),
            "created: {cols:?}"
        );
        let def = {
            let mut s = open(&helixdb()).await?;
            s.definition(&dbine_driver::ObjectRef {
                kind: "label".into(),
                schema: None,
                name: HX.into(),
            })
            .await
            .map_err(|e| e.to_string())?
            .unwrap_or_default()
        };
        check!(def.contains(r#""metric":"cosine""#), "emb's index: {def}");
        check!(
            def.contains(r#""metric":"euclidean""#),
            "half's index: {def}"
        );
        check!(def.contains(r#""unique":true"#), "id's index: {def}");
        // The nodes.
        let nodes = hx_rows(&format!(
            "MATCH (n:{HX}) RETURN n.id AS id, n.name AS name, n.price AS price, n.active AS active, \
             n.created AS created, n.meta AS meta, n.emb AS emb, n.half AS half ORDER BY id"
        ))
        .await?;
        println!("nodes: {nodes:?}");
        check!(nodes.len() == 3, "{nodes:?}");
        let get = |i: usize, k: &str| nodes[i].get(k).cloned().unwrap_or(Value::Null);
        check!(
            get(0, "name") == "uno" && get(0, "price") == 12.5 && get(0, "active") == true,
            "{:?}",
            nodes[0]
        );
        check!(
            get(0, "created") == "2024-01-31T10:00:00.000Z",
            "{:?}",
            nodes[0]
        );
        check!(
            json_cell(&get(0, "meta")) == serde_json::json!({"a": 1, "tags": ["x", "y"]}),
            "{:?}",
            nodes[0]
        );
        check!(
            close(
                &dense(&get(0, "emb")).unwrap_or_default(),
                &[1.0, 0.0, 0.0, 0.0]
            ),
            "{:?}",
            nodes[0]
        );
        check!(
            close(
                &dense(&get(0, "half")).unwrap_or_default(),
                &[0.5, 0.25, 1.0]
            ),
            "{:?}",
            nodes[0]
        );
        check!(
            get(1, "half").is_null() && get(1, "price").is_null(),
            "{:?}",
            nodes[1]
        );
        check!(
            get(2, "created") == "2023-06-01T00:00:00.500Z",
            "{:?}",
            nodes[2]
        );
        check!(
            json_cell(&get(2, "meta")) == serde_json::json!([1, 2]),
            "{:?}",
            nodes[2]
        );
        // A similarity search over what came.
        let hits = hx_rows(&format!(
            "POST /v2/query\n{{\"request_type\":\"read\",\"query\":{{\"read\":{{\"entries\":[{{\"query\":{{\"name\":\"hits\",\"root\":{{\"value_map\":{{\"input\":{{\"vector_search_nodes\":{{\"label\":\"{HX}\",\"property\":\"emb\",\"query_vector\":{{\"value\":{{\"f32_array\":[0,0.6,0,0.8]}}}},\"k\":{{\"literal\":1}}}}}},\"properties\":[\"name\"]}}}}}}}}],\"returns\":[\"hits\"]}}}}}}"
        ))
        .await?;
        check!(
            hits.first().and_then(|h| h.get("name")) == Some(&Value::from("dos")),
            "{hits:?}"
        );
        Ok(())
    };
    guarded(body, clean()).await;
}

// ---- Graph labels as sources -------------------------------------------------------------

const HXB_DOC: &str = "dbine_it_migback_hx_doc";
const HXB_CITES: &str = "dbine_it_migback_hx_cites";
const HXB_DB: &str = "dbine_e2e_migback_hx";

/// HelixDB's native `eq` on `$label`.
fn hx_label_is(l: &str) -> String {
    format!(
        "{{\"eq\":{{\"left\":{{\"property\":\"$label\"}},\"right\":{{\"constant\":{{\"string\":\"{l}\"}}}}}}}}"
    )
}

/// Drops the edges with label `edges`, the nodes with label `nodes` and the vector index on
/// `nodes.emb`.
async fn hx_drop_graph(nodes: &str, edges: &str) -> Res<()> {
    sql(
        &helixdb(),
        &hx_write(&format!(
            "{{\"drop\":{{\"input\":{{\"edges_where\":{{\"predicate\":{}}}}}}}}}",
            hx_label_is(edges)
        )),
    )
    .await?;
    sql(
        &helixdb(),
        &hx_write(&format!(
            "{{\"drop\":{{\"input\":{{\"nodes_where\":{{\"predicate\":{}}}}}}}}}",
            hx_label_is(nodes)
        )),
    )
    .await?;
    let spec = format!(
        "{{\"node_vector\":{{\"label\":\"{nodes}\",\"property\":\"emb\",\"dimension\":3,\"metric\":\"cosine\"}}}}"
    );
    // Not there: `index_not_found`, which is fine.
    let _ = sql(
        &helixdb(),
        &hx_write(&format!("{{\"drop_index\":{{\"spec\":{spec}}}}}")),
    )
    .await;
    Ok(())
}

/// A number as a result gives it (a JSON number or its text).
fn float(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

/// A boolean as a result gives it (`true`, or PostgreSQL's text `t` / `f`).
fn truth(v: &Value) -> Option<bool> {
    v.as_bool().or(match v.as_str() {
        Some("t" | "true") => Some(true),
        Some("f" | "false") => Some(false),
        _ => None,
    })
}

/// Plan arguments for several source tables.
fn plan_args_of(database: &str, tables: &[&str], target_driver: &str) -> PlanArgs {
    let mut a = plan_args(database, tables[0], target_driver);
    a.tables = tables
        .iter()
        .map(|t| TableRef {
            schema: None,
            name: t.to_string(),
        })
        .collect();
    a
}

/// HelixDB → pgvector: a node label becomes a table of its properties with the node's `$id` as
/// its key (and its vector property, which a vector index searches, a `vector(3)` with an HNSW
/// cosine index); an edge label, a table with its `$id`, `$from` and `$to` and its properties,
/// whose ends are foreign keys to the node table (the label it joins). The ends join the rows
/// back as the edges joined the nodes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-helixdb"]
async fn vector_live_migration_moves_a_helixdb_label_and_its_edges_into_pgvector() {
    let clean = || async {
        pg_db_drop(HXB_DB).await?;
        hx_drop_graph(HXB_DOC, HXB_CITES).await
    };
    clean().await.expect("clean up first");
    let body = async {
        sql(
            &helixdb(),
            &format!(
                "CREATE (a:{HXB_DOC} {{title: 'uno', n: 1, price: 12.5, active: true, tags: ['x', 'y'], emb: [1.0, 0.0, 0.0]}}), \
                 (b:{HXB_DOC} {{title: 'dos', n: 2, active: false, emb: [0.0, 1.0, 0.0]}}), \
                 (c:{HXB_DOC} {{title: 'tres', n: 3, price: 3.0}}), \
                 (a)-[:{HXB_CITES} {{w: 0.5}}]->(b), (a)-[:{HXB_CITES} {{w: 1.5, note: 'x'}}]->(c), \
                 (b)-[:{HXB_CITES} {{w: 2.0}}]->(c)"
            ),
        )
        .await?;
        sql(
            &helixdb(),
            &hx_write(&format!(
                "{{\"create_index\":{{\"spec\":{{\"node_vector\":{{\"label\":\"{HXB_DOC}\",\"property\":\"emb\",\"dimension\":3,\"metric\":\"cosine\"}}}},\"if_not_exists\":true}}}}"
            )),
        )
        .await?;
        // The vector column once its index is up.
        let mut up = false;
        for _ in 0..100 {
            let mut s = open(&helixdb()).await?;
            let cols = s
                .columns(&dbine_driver::ObjectRef {
                    kind: "label".into(),
                    schema: None,
                    name: HXB_DOC.into(),
                })
                .await
                .map_err(|e| e.to_string())?;
            if cols
                .iter()
                .any(|c| c.name == "emb" && c.data_type == "vector(3)")
            {
                up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        check!(up, "emb's vector index never came up");
        pg_db(HXB_DB).await?;
        let e = env(
            "hx-back",
            &[("src", &helixdb()), ("tgt", &pgvector(HXB_DB))],
        );
        let args = || plan_args_of("", &[HXB_DOC, HXB_CITES], "postgres");
        let p = plan(&e.state, &args()).await.map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        check!(
            p.available.iter().any(|t| t.name == HXB_DOC)
                && p.available.iter().any(|t| t.name == HXB_CITES),
            "the labels aren't migration sources: {:?}",
            p.available.iter().map(|t| &t.name).collect::<Vec<_>>()
        );
        check!(
            p.tables.len() == 2,
            "{:?}",
            p.tables.iter().map(|t| &t.source).collect::<Vec<_>>()
        );
        let r = migrate(&e, "hx-back", args(), HXB_DB).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        check!(
            !r.notes.iter().any(|n| n.contains("no se copian")),
            "columns left out: {:?}",
            r.notes
        );
        for (table, column, want) in [
            (HXB_DOC, "title", "text"),
            (HXB_DOC, "n", "bigint"),
            (HXB_DOC, "price", "double precision"),
            (HXB_DOC, "active", "boolean"),
            (HXB_DOC, "emb", "vector(3)"),
            (HXB_CITES, "w", "double precision"),
            (HXB_CITES, "note", "text"),
        ] {
            let got = pg_type(HXB_DB, table, column).await?;
            check!(got == want, "{table}.{column} is {got}, want {want}");
        }
        let id_type = pg_type(HXB_DB, HXB_DOC, "$id").await?;
        for (table, column) in [(HXB_CITES, "$id"), (HXB_CITES, "$from"), (HXB_CITES, "$to")] {
            let got = pg_type(HXB_DB, table, column).await?;
            check!(
                got == id_type,
                "{table}.{column} is {got}, the node ids {id_type}"
            );
        }
        // The keys and the ends' foreign keys, as the catalog has them.
        let keys = rows(
            &pgvector(HXB_DB),
            &format!(
                "SELECT conrelid::regclass::text, contype::text, pg_get_constraintdef(oid) FROM pg_constraint \
                 WHERE conrelid IN ('{HXB_DOC}'::regclass, '{HXB_CITES}'::regclass) ORDER BY 1, 2, 3"
            ),
        )
        .await?;
        println!("constraints: {keys:?}");
        let has = |t: &str, kind: &str, def: &str| {
            keys.iter().any(|k| {
                k[0] == t && k[1] == kind && k[2].as_str().is_some_and(|d| d.contains(def))
            })
        };
        check!(has(HXB_DOC, "p", "PRIMARY KEY (\"$id\")"), "{keys:?}");
        check!(has(HXB_CITES, "p", "PRIMARY KEY (\"$id\")"), "{keys:?}");
        check!(
            has(
                HXB_CITES,
                "f",
                &format!("FOREIGN KEY (\"$from\") REFERENCES {HXB_DOC}(\"$id\")")
            ),
            "{keys:?}"
        );
        check!(
            has(
                HXB_CITES,
                "f",
                &format!("FOREIGN KEY (\"$to\") REFERENCES {HXB_DOC}(\"$id\")")
            ),
            "{keys:?}"
        );
        let hnsw = rows(
            &pgvector(HXB_DB),
            &format!("SELECT indexdef FROM pg_indexes WHERE tablename = '{HXB_DOC}' AND indexdef LIKE '%hnsw%'"),
        )
        .await?;
        check!(
            hnsw.iter().any(|r| r[0]
                .as_str()
                .is_some_and(|d| d.contains("vector_cosine_ops"))),
            "emb's index: {hnsw:?}"
        );
        // The rows, and the edges joining them as they joined the nodes.
        let docs = rows(
            &pgvector(HXB_DB),
            &format!(
                "SELECT title, n, price, active, tags::text, emb::text FROM {HXB_DOC} ORDER BY n"
            ),
        )
        .await?;
        println!("docs: {docs:?}");
        check!(docs.len() == 3, "{docs:?}");
        check!(
            docs[0][0] == "uno"
                && int(&docs[0][1]) == 1
                && float(&docs[0][2]) == Some(12.5)
                && truth(&docs[0][3]) == Some(true),
            "{:?}",
            docs[0]
        );
        check!(truth(&docs[1][3]) == Some(false), "{:?}", docs[1]);
        check!(
            json_cell(&docs[0][4]) == serde_json::json!(["x", "y"]),
            "tags: {:?}",
            docs[0][4]
        );
        check!(
            close(&dense(&docs[0][5]).unwrap_or_default(), &[1.0, 0.0, 0.0]),
            "emb: {:?}",
            docs[0][5]
        );
        check!(docs[1][2].is_null() && docs[2][5].is_null(), "{docs:?}");
        let joined = rows(
            &pgvector(HXB_DB),
            &format!(
                "SELECT a.title, b.title, e.w, e.note FROM {HXB_CITES} e \
                 JOIN {HXB_DOC} a ON a.\"$id\" = e.\"$from\" JOIN {HXB_DOC} b ON b.\"$id\" = e.\"$to\" ORDER BY e.w"
            ),
        )
        .await?;
        println!("edges: {joined:?}");
        let want = [
            ("uno", "dos", 0.5, None),
            ("uno", "tres", 1.5, Some("x")),
            ("dos", "tres", 2.0, None),
        ];
        check!(joined.len() == want.len(), "{joined:?}");
        for (g, (a, b, w, note)) in joined.iter().zip(want) {
            check!(
                g[0] == a && g[1] == b && float(&g[2]) == Some(w) && g[3].as_str() == note,
                "{g:?}"
            );
        }
        // The ids are HelixDB's own.
        let hx_ids = hx_rows(&format!(
            "MATCH (d:{HXB_DOC}) RETURN id(d) AS id, d.title AS title"
        ))
        .await?;
        let pg_ids = rows(
            &pgvector(HXB_DB),
            &format!("SELECT \"$id\"::text, title FROM {HXB_DOC}"),
        )
        .await?;
        for h in &hx_ids {
            let id = h.get("id").map(|v| int(v).to_string()).unwrap_or_default();
            check!(
                pg_ids
                    .iter()
                    .any(|p| p[0].as_str() == Some(id.as_str()) && p[1] == h["title"]),
                "{h:?} not in {pg_ids:?}"
            );
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

const HX_BACK_DB: &str = "dbine_e2e_migvec_hx_back";

/// pgvector → HelixDB → pgvector: the label migrated above comes back into a new database with
/// the source's values (the key `id` a property there, a column again here, next to the nodes'
/// `$id`), its vectors with their dimensions, and the timestamps as HelixDB keeps them
/// (milliseconds, UTC).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-helixdb"]
async fn vector_live_migration_moves_a_helixdb_label_back_into_pgvector() {
    let clean = || async {
        pg_db_drop(HX_DB).await?;
        pg_db_drop(HX_BACK_DB).await?;
        hx_drop(HX).await
    };
    clean().await.expect("clean up first");
    let body = async {
        pg_hx_source().await?;
        pg_into_helixdb("hx-there").await?;
        // The vectors are columns of the label once their indexes are up.
        let mut up = false;
        for _ in 0..100 {
            let mut s = open(&helixdb()).await?;
            let cols = s
                .columns(&dbine_driver::ObjectRef {
                    kind: "label".into(),
                    schema: None,
                    name: HX.into(),
                })
                .await
                .map_err(|e| e.to_string())?;
            if cols
                .iter()
                .filter(|c| c.data_type.starts_with("vector("))
                .count()
                == 2
            {
                up = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        check!(up, "the vector indexes never came up");
        pg_db(HX_BACK_DB).await?;
        let e = env(
            "hx-back",
            &[("src", &helixdb()), ("tgt", &pgvector(HX_BACK_DB))],
        );
        let p = plan(&e.state, &plan_args("", HX, "postgres"))
            .await
            .map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        let r = migrate(&e, "hx-back", plan_args("", HX, "postgres"), HX_BACK_DB).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        check!(
            !r.notes.iter().any(|n| n.contains("no se copian")),
            "columns left out: {:?}",
            r.notes
        );
        for (column, want) in [
            ("id", "bigint"),
            ("name", "text"),
            ("price", "double precision"),
            ("active", "boolean"),
            ("meta", "jsonb"),
            ("emb", "vector(4)"),
            ("half", "vector(3)"),
        ] {
            let got = pg_type(HX_BACK_DB, HX, column).await?;
            check!(got == want, "{column} is {got}, want {want}");
        }
        let created = pg_type(HX_BACK_DB, HX, "created").await?;
        check!(created.starts_with("timestamp"), "created is {created}");
        let want = rows(
            &pgvector(HX_DB),
            &format!(
                "SELECT id, name, price::float8, active, created, meta::text, emb::text, half::vector::text \
                 FROM {HX} ORDER BY id"
            ),
        )
        .await?;
        let got = rows(
            &pgvector(HX_BACK_DB),
            &format!(
                "SELECT id, name, price, active, created::timestamptz, meta, emb::text, half::text, \"$id\" \
                 FROM {HX} ORDER BY id"
            ),
        )
        .await?;
        println!("source: {want:?}\nback:   {got:?}");
        check!(got.len() == want.len(), "rows: {got:?}");
        let mut ids = HashSet::new();
        for (g, w) in got.iter().zip(&want) {
            let id = int(&w[0]);
            check!(int(&g[0]) == id, "ids: {got:?}");
            check!(g[1] == w[1], "{id}: name {:?} / {:?}", g[1], w[1]);
            check!(
                float(&g[2]) == float(&w[2]),
                "{id}: price {:?} / {:?}",
                g[2],
                w[2]
            );
            check!(
                truth(&g[3]) == truth(&w[3]),
                "{id}: active {:?} / {:?}",
                g[3],
                w[3]
            );
            check!(g[4] == w[4], "{id}: created {:?} / {:?}", g[4], w[4]);
            check!(
                json_cell(&g[5]) == json_cell(&w[5]),
                "{id}: meta {:?} / {:?}",
                g[5],
                w[5]
            );
            for (k, name) in [(6, "emb"), (7, "half")] {
                let (a, b) = (dense(&g[k]), dense(&w[k]));
                check!(
                    match (&a, &b) {
                        (Some(a), Some(b)) => close(a, b),
                        (None, None) => true,
                        _ => false,
                    },
                    "{id}: {name} {:?} / {:?}",
                    g[k],
                    w[k]
                );
            }
            // Each node's own id, once.
            check!(
                !g[8].is_null() && ids.insert(g[8].to_string()),
                "{id}: $id {:?}",
                g[8]
            );
        }
        Ok(())
    };
    guarded(body, clean()).await;
}

// ---- Neo4j -------------------------------------------------------------------------------

const NEO_PERSON: &str = "DbineMigPerson";
const NEO_COMPANY: &str = "DbineMigCompany";
const NEO_WORKS: &str = "DBINE_MIG_WORKS_AT";
const NEO_KNOWS: &str = "DBINE_MIG_KNOWS";
const NEO_DB: &str = "dbine_e2e_mig_neo4j";

/// `dbine-test-neo4j` (`DBINE_TEST_NEO4J_URL`, `user:pass@host:port`, default
/// `neo4j:dbine-test-pass@127.0.0.1:17687`).
fn neo4j() -> ConnectionConfig {
    let url = env_or(
        "DBINE_TEST_NEO4J_URL",
        "neo4j:dbine-test-pass@127.0.0.1:17687",
    );
    let (auth, hostport) = url.rsplit_once('@').unwrap_or(("", url.as_str()));
    let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
    let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "7687"));
    ConnectionConfig {
        driver: "neo4j".into(),
        host: host.into(),
        port: port.parse().unwrap_or(7687),
        username: (!user.is_empty()).then(|| user.to_string()),
        password: (!pass.is_empty()).then(|| pass.to_string()),
        ..Default::default()
    }
}

/// `dbine-test-memgraph` (`DBINE_TEST_MEMGRAPH_URL`, `host:port`, default `127.0.0.1:27687`).
fn memgraph() -> ConnectionConfig {
    let url = env_or("DBINE_TEST_MEMGRAPH_URL", "127.0.0.1:27687");
    let (host, port) = url.rsplit_once(':').unwrap_or((url.as_str(), "7687"));
    ConnectionConfig {
        driver: "memgraph".into(),
        host: host.into(),
        port: port.parse().unwrap_or(7687),
        ..Default::default()
    }
}

async fn graph_drop(graph: &ConnectionConfig) -> Res<()> {
    sql(
        graph,
        &format!("MATCH (n) WHERE n:{NEO_PERSON} OR n:{NEO_COMPANY} DETACH DELETE n"),
    )
    .await
    .map(|_| ())
}

/// Neo4j → PostgreSQL: each label becomes a table of its properties with the node's
/// `elementId` as `$id`, its key; each relationship type a table with its own `$id`, `$from`
/// and `$to` (its start and end nodes' ids, which join the node tables back) and its
/// properties, a type without properties too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-neo4j"]
async fn live_migration_moves_neo4j_labels_and_relationships_into_postgres() {
    graph_into_postgres(&neo4j(), "elementId(n)").await;
}

/// Memgraph → PostgreSQL, the same way: its ids are `id`'s, as text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs dbine-test-pgvector and dbine-test-memgraph"]
async fn live_migration_moves_memgraph_labels_and_relationships_into_postgres() {
    graph_into_postgres(&memgraph(), "toString(id(n))").await;
}

/// The migration of `graph`'s labels and relationship types into PostgreSQL; `id_of_n` reads a
/// node's id as the migration copies it.
async fn graph_into_postgres(graph: &ConnectionConfig, id_of_n: &str) {
    let tag = graph.driver.clone();
    // Its own database: the engines' tests may run at once.
    let db = format!("{NEO_DB}_{tag}");
    let db = db.as_str();
    let clean = || async {
        pg_db_drop(db).await?;
        graph_drop(graph).await
    };
    clean().await.expect("clean up first");
    let body = async {
        sql(
            graph,
            &format!(
                "CREATE (a:{NEO_PERSON} {{name: 'ana', age: 31}}), (b:{NEO_PERSON} {{name: 'beto'}}), \
                 (c:{NEO_COMPANY} {{title: 'acme'}}), \
                 (a)-[:{NEO_WORKS} {{since: 2020}}]->(c), (b)-[:{NEO_WORKS} {{since: 2021}}]->(c), \
                 (a)-[:{NEO_KNOWS}]->(b)"
            ),
        )
        .await?;
        pg_db(db).await?;
        let e = env(&tag, &[("src", graph), ("tgt", &pgvector(db))]);
        let args = || {
            plan_args_of(
                "",
                &[NEO_PERSON, NEO_COMPANY, NEO_WORKS, NEO_KNOWS],
                "postgres",
            )
        };
        let p = plan(&e.state, &args()).await.map_err(|e| e.to_string())?;
        println!("postgres plan:\n{}\nissues: {:?}", p.script, p.issues);
        check!(
            p.tables.len() == 4,
            "{:?}",
            p.tables.iter().map(|t| &t.source).collect::<Vec<_>>()
        );
        let r = migrate(&e, &tag, args(), db).await?;
        println!(
            "postgres run: {:?} {:?}",
            r.tables
                .iter()
                .map(|t| (&t.name, &t.status, t.rows_done, &t.error))
                .collect::<Vec<_>>(),
            r.notes
        );
        // Upper case names fold to PostgreSQL's lower case; mixed case ones stay, quoted.
        let (person, company, works, knows) = (
            format!("\"{NEO_PERSON}\""),
            format!("\"{NEO_COMPANY}\""),
            NEO_WORKS.to_lowercase(),
            NEO_KNOWS.to_lowercase(),
        );
        for (table, column, want) in [
            (&person, "$id", "text"),
            (&person, "name", "text"),
            (&person, "age", "bigint"),
            (&company, "$id", "text"),
            (&works, "$id", "text"),
            (&works, "$from", "text"),
            (&works, "$to", "text"),
            (&works, "since", "bigint"),
            (&knows, "$from", "text"),
            (&knows, "$to", "text"),
        ] {
            let got = pg_type(db, table, column).await?;
            check!(got == want, "{table}.{column} is {got}, want {want}");
        }
        let pk = rows(
            &pgvector(db),
            "SELECT conrelid::regclass::text FROM pg_constraint WHERE contype = 'p' \
             AND pg_get_constraintdef(oid) = 'PRIMARY KEY (\"$id\")' ORDER BY 1",
        )
        .await?;
        let mut want_pk = vec![
            company.clone(),
            person.clone(),
            knows.clone(),
            works.clone(),
        ];
        want_pk.sort();
        let mut got_pk: Vec<String> = pk
            .iter()
            .map(|r| r[0].as_str().unwrap_or_default().to_string())
            .collect();
        got_pk.sort();
        check!(got_pk == want_pk, "keys: {pk:?}");
        // The ids are the graph's own.
        let neo_ids = rows(
            graph,
            &format!("MATCH (n:{NEO_PERSON}) RETURN {id_of_n} AS id, n.name AS name ORDER BY name"),
        )
        .await?;
        let pg_ids = rows(
            &pgvector(db),
            &format!("SELECT \"$id\", name FROM {person} ORDER BY name"),
        )
        .await?;
        check!(neo_ids == pg_ids, "{tag} {neo_ids:?} / postgres {pg_ids:?}");
        // The relationships join the nodes back.
        let joined = rows(
            &pgvector(db),
            &format!(
                "SELECT p.name, p.age, c.title, w.since FROM {works} w \
                 JOIN {person} p ON p.\"$id\" = w.\"$from\" JOIN {company} c ON c.\"$id\" = w.\"$to\" \
                 ORDER BY w.since"
            ),
        )
        .await?;
        println!("works: {joined:?}");
        check!(joined.len() == 2, "{joined:?}");
        check!(
            joined[0][0] == "ana"
                && int(&joined[0][1]) == 31
                && joined[0][2] == "acme"
                && int(&joined[0][3]) == 2020,
            "{:?}",
            joined[0]
        );
        check!(
            joined[1][0] == "beto" && joined[1][1].is_null() && int(&joined[1][3]) == 2021,
            "{:?}",
            joined[1]
        );
        let knows_rows = rows(
            &pgvector(db),
            &format!(
                "SELECT a.name, b.name FROM {knows} k \
                 JOIN {person} a ON a.\"$id\" = k.\"$from\" JOIN {person} b ON b.\"$id\" = k.\"$to\""
            ),
        )
        .await?;
        check!(
            knows_rows == vec![vec![Value::from("ana"), Value::from("beto")]],
            "{knows_rows:?}"
        );
        Ok(())
    };
    guarded(body, clean()).await;
}
