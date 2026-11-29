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
//! - Ahnlich: `dbine-test-ahnlich` (`DBINE_TEST_AHNLICH_URL`, default `127.0.0.1:25080`,
//!   without authentication).
//!
//! Ignored by default:
//!
//! ```sh
//! cargo test -p dbine --lib -- --ignored vector_live_migration --test-threads=1 --nocapture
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
