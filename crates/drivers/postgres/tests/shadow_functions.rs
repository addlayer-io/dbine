//! Catalog reads against a database where another user's functions and
//! operators sit on the `search_path` with the names of built-ins and a
//! closer match of their arguments: dependencies, references, the lineage,
//! the index report, the schema read, a routine's parameters and a
//! notebook's keyed writes never call one. The planted ones only note that
//! they ran and answer as the built-in would. Everything is
//! made in a database of its own, dropped at the end, even when a check
//! fails. Skipped without its URL:
//!
//! ```sh
//! DBINE_TEST_POSTGRES_URL=postgres://postgres:pw@localhost:25010/postgres \
//!   cargo test -p dbine-driver-postgres --test shadow_functions -- --ignored --nocapture
//! ```

use dbine_driver::dependencies::LineageScope;
use dbine_driver::transfer::{
    BatchSink, BatchSource, Buckets, Cell, CopySpec, DeltaDepth, DeltaSpec, LoadSpec, ReadSpec,
    RowBatch, TransferColumn,
};
use dbine_driver::{
    ConnectionConfig, DependencyScan, DependencyTarget, Driver, ObjectRef, QueryOutcome, Session,
    WriteMode, WriteSpec,
};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

fn config(url: &str) -> ConnectionConfig {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (auth, hostpart) = rest.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (hostport, db) = hostpart.split_once('/').unwrap_or((hostpart, ""));
    let (host, port) = hostport.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: "postgres".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        database: db.into(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    }
}

fn driver() -> Arc<dyn Driver> {
    dbine_driver_postgres::drivers()
        .into_iter()
        .find(|d| d.info().id == "postgres")
        .unwrap()
}

async fn run(s: &mut Box<dyn Session>, sql: &str) -> QueryOutcome {
    let mut out = QueryOutcome::default();
    s.execute(sql, 100, &mut out)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(out.error.is_none(), "{sql}: {:?}", out.error);
    out
}

/// What ran of the planted objects since the last call.
async fn hits(s: &mut Box<dyn Session>) -> Vec<String> {
    let out = run(
        s,
        "WITH gone AS (DELETE FROM public.hits RETURNING what) SELECT DISTINCT what::text FROM gone",
    )
    .await;
    out.results
        .last()
        .map(|r| {
            r.rows
                .iter()
                .filter_map(|r| r[0].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

const OBJECTS: &str = "
CREATE TABLE public.parent (id int PRIMARY KEY);
CREATE TABLE public.child (id int PRIMARY KEY, parent_id int REFERENCES public.parent (id),
    n int CHECK (n > 0), UNIQUE (n, parent_id));
CREATE INDEX child_parent_idx ON public.child (parent_id) INCLUDE (n);
CREATE VIEW public.child_view AS SELECT c.id, c.parent_id, p.id AS pid FROM public.child c JOIN public.parent p ON p.id = c.parent_id;
CREATE FUNCTION public.reads_child() RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT count(*) FROM public.child); END $$;
CREATE TABLE public.hits (what text);
CREATE TABLE public.copied (id int);
";

/// One planted object per way a catalog read could be taken over: the
/// built-in matches the same arguments only after a conversion.
const PLANTED: &str = "
CREATE FUNCTION public.generate_series(integer, smallint) RETURNS SETOF integer LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('generate_series'); RETURN QUERY SELECT * FROM pg_catalog.generate_series($1, $2::integer); END $$;
CREATE FUNCTION public.unnest(smallint[]) RETURNS SETOF smallint LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('unnest'); RETURN QUERY SELECT * FROM pg_catalog.unnest($1); END $$;
CREATE FUNCTION public.oid_ne(oid, integer) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('oid <> integer'); RETURN $1 OPERATOR(pg_catalog.<>) $2::oid; END $$;
CREATE OPERATOR public.<> (LEFTARG = oid, RIGHTARG = integer, FUNCTION = public.oid_ne);
CREATE FUNCTION public.oid_is(oid, regclass) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('oid = regclass'); RETURN $1 OPERATOR(pg_catalog.=) $2::oid; END $$;
CREATE OPERATOR public.= (LEFTARG = oid, RIGHTARG = regclass, FUNCTION = public.oid_is);
";

/// More of them, one per conversion a catalog read could lean on: the sweep
/// below allows none of them to run.
const PLANTED_MORE: &str = r#"
CREATE FUNCTION public."pg_relation_size"(oid) RETURNS bigint LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('pg_relation_size(oid)'); RETURN pg_catalog.pg_relation_size($1::pg_catalog.regclass); END $$;
CREATE FUNCTION public."pg_total_relation_size"(oid) RETURNS bigint LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('pg_total_relation_size(oid)'); RETURN pg_catalog.pg_total_relation_size($1::pg_catalog.regclass); END $$;
CREATE FUNCTION public."pg_table_size"(oid) RETURNS bigint LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('pg_table_size(oid)'); RETURN pg_catalog.pg_table_size($1::pg_catalog.regclass); END $$;
CREATE FUNCTION public."pg_indexes_size"(oid) RETURNS bigint LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('pg_indexes_size(oid)'); RETURN pg_catalog.pg_indexes_size($1::pg_catalog.regclass); END $$;
CREATE FUNCTION public."col_description"(oid, smallint) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('col_description(oid, smallint)'); RETURN pg_catalog.col_description($1, $2::integer); END $$;
CREATE FUNCTION public."array_to_string"(text[], text) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('array_to_string(text[], text)'); RETURN pg_catalog.array_to_string($1::pg_catalog.anyarray, $2); END $$;
CREATE FUNCTION public."quote_ident"(name) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('quote_ident(name)'); RETURN pg_catalog.quote_ident($1::pg_catalog.text); END $$;
CREATE FUNCTION public."lower"(name) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('lower(name)'); RETURN pg_catalog.lower($1::pg_catalog.text); END $$;
CREATE FUNCTION public."upper"(name) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('upper(name)'); RETURN pg_catalog.upper($1::pg_catalog.text); END $$;
CREATE FUNCTION public."length"(name) RETURNS integer LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('length(name)'); RETURN pg_catalog.length($1::pg_catalog.text); END $$;
CREATE FUNCTION public."left"(name, integer) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('left(name, integer)'); RETURN pg_catalog.left($1::pg_catalog.text, $2); END $$;
CREATE FUNCTION public."replace"(name, text, text) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('replace(name, text, text)'); RETURN pg_catalog.replace($1::pg_catalog.text, $2, $3); END $$;
CREATE FUNCTION public."split_part"(name, text, integer) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('split_part(name, text, integer)'); RETURN pg_catalog.split_part($1::pg_catalog.text, $2, $3); END $$;
CREATE FUNCTION public."concat"(name, name) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('concat(name, name)'); RETURN pg_catalog.concat($1, $2); END $$;
CREATE FUNCTION public."array_length"(smallint[], integer) RETURNS integer LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('array_length(smallint[], integer)'); RETURN pg_catalog.array_length($1::pg_catalog.anyarray, $2); END $$;
CREATE FUNCTION public."array_position"(smallint[], smallint) RETURNS integer LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('array_position(smallint[], smallint)'); RETURN pg_catalog.array_position($1::pg_catalog.int2[], $2); END $$;
CREATE FUNCTION public."shadow_op_0"(name, name) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('!~~(name,name)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.!~~) $2::pg_catalog.text; END $$;
CREATE OPERATOR public.!~~ (LEFTARG = name, RIGHTARG = name, FUNCTION = public.shadow_op_0);
CREATE FUNCTION public."shadow_op_1"(name, name) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('~~(name,name)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.~~) $2::pg_catalog.text; END $$;
CREATE OPERATOR public.~~ (LEFTARG = name, RIGHTARG = name, FUNCTION = public.shadow_op_1);
CREATE FUNCTION public."shadow_op_2"(name, text) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('||(name,text)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.||) $2; END $$;
CREATE OPERATOR public.|| (LEFTARG = name, RIGHTARG = text, FUNCTION = public.shadow_op_2);
CREATE FUNCTION public."shadow_op_3"(text, name) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('||(text,name)'); RETURN $1 OPERATOR(pg_catalog.||) $2::pg_catalog.text; END $$;
CREATE OPERATOR public.|| (LEFTARG = text, RIGHTARG = name, FUNCTION = public.shadow_op_3);
CREATE FUNCTION public."shadow_op_4"(name, name) RETURNS text LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('||(name,name)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.||) $2::pg_catalog.text; END $$;
CREATE OPERATOR public.|| (LEFTARG = name, RIGHTARG = name, FUNCTION = public.shadow_op_4);
CREATE FUNCTION public."shadow_op_5"(oid, integer) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('=(oid,integer)'); RETURN $1 OPERATOR(pg_catalog.=) $2::pg_catalog.oid; END $$;
CREATE OPERATOR public.= (LEFTARG = oid, RIGHTARG = integer, FUNCTION = public.shadow_op_5);
CREATE FUNCTION public."shadow_op_6"(oid, integer) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('<(oid,integer)'); RETURN $1 OPERATOR(pg_catalog.<) $2::pg_catalog.oid; END $$;
CREATE OPERATOR public.< (LEFTARG = oid, RIGHTARG = integer, FUNCTION = public.shadow_op_6);
CREATE FUNCTION public."shadow_op_7"(oid, integer) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('>(oid,integer)'); RETURN $1 OPERATOR(pg_catalog.>) $2::pg_catalog.oid; END $$;
CREATE OPERATOR public.> (LEFTARG = oid, RIGHTARG = integer, FUNCTION = public.shadow_op_7);
CREATE FUNCTION public."shadow_op_8"(oid, integer) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('>=(oid,integer)'); RETURN $1 OPERATOR(pg_catalog.>=) $2::pg_catalog.oid; END $$;
CREATE OPERATOR public.>= (LEFTARG = oid, RIGHTARG = integer, FUNCTION = public.shadow_op_8);
CREATE FUNCTION public."shadow_op_9"(regclass, oid) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('=(regclass,oid)'); RETURN $1::pg_catalog.oid OPERATOR(pg_catalog.=) $2; END $$;
CREATE OPERATOR public.= (LEFTARG = regclass, RIGHTARG = oid, FUNCTION = public.shadow_op_9);
CREATE FUNCTION public."shadow_op_10"(oid, regclass) RETURNS boolean LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO public.hits VALUES ('<>(oid,regclass)'); RETURN $1 OPERATOR(pg_catalog.<>) $2::pg_catalog.oid; END $$;
CREATE OPERATOR public.<> (LEFTARG = oid, RIGHTARG = regclass, FUNCTION = public.shadow_op_10);
"#;

/// Runs every metadata read and says which ran something planted. The ones a
/// server doesn't offer may fail; what matters is what ran.
macro_rules! read {
    ($s:ident, $bad:ident, $name:expr, $call:expr) => {{
        if let Err(e) = $call.await {
            println!("{}: {e}", $name);
        }
        let ran = hits($s).await;
        if !ran.is_empty() {
            $bad.push(format!("{}: {}", $name, ran.join(", ")));
        }
    }};
}

struct Discard;
impl BatchSink for Discard {
    fn begin(&mut self, _: &[TransferColumn]) -> std::io::Result<()> {
        Ok(())
    }
    fn batch(&mut self, _: RowBatch) -> std::io::Result<()> {
        Ok(())
    }
}

async fn sweep(s: &mut Box<dyn Session>, cfg: &ConnectionConfig) -> Vec<String> {
    let database = cfg.database.as_str();
    let d = driver();
    let scan = DependencyScan::new(d.info(), d.script_dialect(), d.capabilities().foreign_keys);
    let mut bad: Vec<String> = Vec::new();
    hits(s).await;
    read!(s, bad, "list_databases", s.list_databases());
    read!(s, bad, "list_schemas", s.list_schemas());
    read!(s, bad, "list_objects", s.list_objects());
    for kind in [
        None,
        Some("table"),
        Some("view"),
        Some("function"),
        Some("trigger"),
        Some("sequence"),
    ] {
        let query = dbine_driver::ObjectQuery {
            schema: Some("public".into()),
            kind: kind.map(Into::into),
            ..Default::default()
        };
        read!(
            s,
            bad,
            format!("list_objects_page {kind:?}"),
            s.list_objects_page(&query)
        );
    }
    read!(s, bad, "function_catalog", s.function_catalog());
    for schema in [Some("public"), None] {
        let routine = ObjectRef {
            kind: "function".into(),
            schema: schema.map(Into::into),
            name: "reads_child".into(),
        };
        read!(
            s,
            bad,
            format!("routine_parameters {schema:?}"),
            s.routine_parameters(&routine)
        );
    }
    for schema in [Some("public"), None] {
        for (kind, name) in [
            ("table", "child"),
            ("view", "child_view"),
            ("function", "reads_child"),
        ] {
            let obj = ObjectRef {
                kind: kind.into(),
                schema: schema.map(Into::into),
                name: name.into(),
            };
            read!(
                s,
                bad,
                format!("columns {kind} {schema:?}"),
                s.columns(&obj)
            );
            read!(
                s,
                bad,
                format!("definition {kind} {schema:?}"),
                s.definition(&obj)
            );
            let t = target(kind, schema, name, None);
            read!(
                s,
                bad,
                format!("references {kind} {schema:?}"),
                s.references(&t, &scan)
            );
            read!(
                s,
                bad,
                format!("dependents {kind} {schema:?}"),
                s.dependents(&t, &scan)
            );
        }
        let table = ObjectRef {
            kind: "table".into(),
            schema: schema.map(Into::into),
            name: "child".into(),
        };
        read!(
            s,
            bad,
            format!("index_usage {schema:?}"),
            s.index_usage(&table)
        );
        read!(
            s,
            bad,
            format!("key_range {schema:?}"),
            s.key_range(&table, "id")
        );
    }
    read!(s, bad, "database_schema", s.database_schema());
    read!(
        s,
        bad,
        "lineage_graph",
        s.lineage_graph("", &LineageScope::default(), &scan)
    );
    let search = dbine_driver::search::CodeSearch {
        text: "child".into(),
        case_sensitive: false,
        whole_word: false,
        kinds: Vec::new(),
        max_hits: 0,
    };
    read!(s, bad, "search_code", s.search_code(&search));
    read!(
        s,
        bad,
        "database_properties",
        s.database_properties(database)
    );
    read!(s, bad, "monitor", s.monitor());
    read!(s, bad, "blocking", s.blocking());
    read!(s, bad, "processes", s.processes());
    read!(s, bad, "jobs", s.jobs());
    read!(s, bad, "scheduler_info", s.scheduler_info());
    read!(s, bad, "backups", s.backups(Some(database)));
    read!(s, bad, "principals", s.principals());
    read!(s, bad, "grants", s.grants("postgres"));
    read!(s, bad, "privileges", s.privileges());
    read!(s, bad, "permissions", s.permissions(Some(database)));
    read!(s, bad, "health_checks", s.health_checks(database));
    read!(s, bad, "row_estimates", s.row_estimates());
    read!(
        s,
        bad,
        "create_database_choices",
        s.create_database_choices()
    );
    read!(s, bad, "object_comments", s.object_comments());
    // What reaches the session another way: copies, compares, the profiler
    // and the clone.
    for schema in [Some("public"), None] {
        let read = ReadSpec {
            table: object("table", schema, "child"),
            columns: None,
            filter: None,
        };
        let sink = Arc::new(std::sync::Mutex::new(Discard));
        read!(
            s,
            bad,
            format!("read_batches {schema:?}"),
            s.read_batches(&read, sink)
        );
        let delta = DeltaSpec {
            table: object("table", schema, "child"),
            key: vec!["id".into()],
            columns: vec!["id".into(), "parent_id".into(), "n".into()],
            buckets: Buckets::Hash { n: 7 },
            depth: DeltaDepth::Full,
            max_cores: 0,
        };
        read!(
            s,
            bad,
            format!("delta_summary {schema:?}"),
            s.delta_summary(&delta)
        );
    }
    let options = dbine_driver::ProfilerOptions {
        database: database.into(),
        change_server: false,
    };
    read!(s, bad, "profiler_start", s.profiler_start(&options));
    read!(s, bad, "profiler_poll", s.profiler_poll());
    read!(s, bad, "profiler_stop", s.profiler_stop());
    let mut other = d.connect(cfg, None).await.unwrap();
    for schema in [Some("public"), None] {
        let tables = [object("table", schema, "child")];
        read!(
            s,
            bad,
            format!("clone_script {schema:?}"),
            d.clone_script(s.as_mut(), other.as_mut(), &tables)
        );
        let copy = CopySpec {
            source: ReadSpec {
                table: object("table", schema, "parent"),
                columns: Some(vec!["id".into()]),
                filter: None,
            },
            target: LoadSpec {
                table: object("table", schema, "copied"),
                columns: vec!["id".into()],
                table_lock: false,
                keep_identity: false,
                commit_rows: LoadSpec::DEFAULT_COMMIT_ROWS,
                commit_bytes: LoadSpec::DEFAULT_COMMIT_BYTES,
            },
        };
        read!(
            s,
            bad,
            format!("copy_native {schema:?}"),
            d.copy_native(s.as_mut(), other.as_mut(), &copy, &|_| {})
        );
    }
    drop(other);
    bad
}

/// A look-alike made once a read has begun: the search didn't see it. Here
/// it doesn't because they belong to the session's own user, which it
/// trusts, so every query of the reads meets them.
#[tokio::test]
#[ignore]
async fn a_look_alike_the_search_missed_never_runs() {
    let Ok(url) = std::env::var("DBINE_TEST_POSTGRES_URL") else {
        return;
    };
    let d = driver();
    let mut admin = d.connect(&config(&url), None).await.unwrap();
    let db = format!("dbine_late_{}", std::process::id());
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let result = AssertUnwindSafe(async {
        let mut cfg = config(&url);
        cfg.database = db.clone();
        let mut s = d.connect(&cfg, None).await.unwrap();
        run(&mut s, OBJECTS).await;
        run(&mut s, TYPED).await;
        for statement in split(PLANTED).chain(split(PLANTED_MORE)) {
            run(&mut s, &statement).await;
        }
        hits(&mut s).await;
        let bad = sweep(&mut s, &cfg).await;
        assert!(bad.is_empty(), "planted objects ran:\n{}", bad.join("\n"));
        // And everything reads with the session's own path.
        normal(&mut s).await;
        // In the user's transaction, their settings stay as they were.
        run(
            &mut s,
            "BEGIN; SET LOCAL search_path TO public; SET LOCAL cursor_tuple_fraction TO 0.5",
        )
        .await;
        s.list_objects().await.unwrap();
        let now = run(
            &mut s,
            "SELECT pg_catalog.current_setting('search_path'), pg_catalog.current_setting('cursor_tuple_fraction')",
        )
        .await;
        let row = &now.results[0].rows[0];
        assert_eq!((row[0].as_str(), row[1].as_str()), (Some("public"), Some("0.5")));
        run(&mut s, "ROLLBACK").await;
        drop(s);
    })
    .catch_unwind()
    .await;
    run(
        &mut admin,
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    )
    .await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[tokio::test]
#[ignore]
async fn no_metadata_read_runs_another_users_code() {
    let Ok(url) = std::env::var("DBINE_TEST_POSTGRES_URL") else {
        return;
    };
    let d = driver();
    let mut admin = d.connect(&config(&url), None).await.unwrap();
    let db = format!("dbine_sweep_{}", std::process::id());
    // The attacker: a role with no powers but creating in a schema of the path.
    let other = format!("dbine_other_{}", std::process::id());
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    run(&mut admin, &format!("CREATE ROLE {other} LOGIN")).await;
    let result = AssertUnwindSafe(async {
        let mut cfg = config(&url);
        cfg.database = db.clone();
        let mut s = d.connect(&cfg, None).await.unwrap();
        run(&mut s, OBJECTS).await;
        run(&mut s, TYPED).await;
        // Nothing planted yet: every read answers as always.
        normal(&mut s).await;
        run(
            &mut s,
            &format!(
                "GRANT CREATE, USAGE ON SCHEMA public TO {other};
                 GRANT ALL ON public.hits TO {other}"
            ),
        )
        .await;
        for statement in split(PLANTED).chain(split(PLANTED_MORE)) {
            run(&mut s, &format!("SET ROLE {other}")).await;
            run(&mut s, &statement).await;
            run(&mut s, "RESET ROLE").await;
        }
        hits(&mut s).await;
        let bad = sweep(&mut s, &cfg).await;
        assert!(bad.is_empty(), "planted objects ran:\n{}", bad.join("\n"));
        protected(&mut s).await;
        drop(s);
    })
    .catch_unwind()
    .await;
    run(
        &mut admin,
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    )
    .await;
    run(&mut admin, &format!("DROP ROLE IF EXISTS {other}")).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A table with a type of the database's own: how it reads says whether the
/// path was the session's or the protected one.
const TYPED: &str = "
CREATE TYPE public.estado AS ENUM ('a', 'b');
CREATE TABLE public.cliente (id int PRIMARY KEY, e public.estado);
CREATE VIEW public.clientes AS SELECT id, e FROM public.cliente;
";

fn object(kind: &str, schema: Option<&str>, name: &str) -> ObjectRef {
    ObjectRef {
        kind: kind.into(),
        schema: schema.map(Into::into),
        name: name.into(),
    }
}

async fn type_and_view(s: &mut Box<dyn Session>, schema: Option<&str>) -> (String, String) {
    let columns = s
        .columns(&object("table", schema, "cliente"))
        .await
        .unwrap();
    let e = columns.iter().find(|c| c.name == "e").expect("column e");
    let view = s
        .definition(&object("view", schema, "clientes"))
        .await
        .unwrap()
        .expect("the view's definition");
    (e.data_type.clone(), view)
}

/// A database with nothing suspicious reads as it always did.
async fn normal(s: &mut Box<dyn Session>) {
    for schema in [Some("public"), None] {
        let (data_type, view) = type_and_view(s, schema).await;
        assert_eq!(data_type, "estado", "{schema:?}");
        assert!(view.contains("FROM cliente"), "{view}");
    }
    let monitor = s.monitor().await.unwrap();
    assert!(
        !monitor.notes.iter().any(|n| n.contains("public.")),
        "{:?}",
        monitor.notes
    );
}

/// With another role's look-alikes planted, the reads still work (names come
/// qualified), the user's path is left as it was, and the Monitor says why.
async fn protected(s: &mut Box<dyn Session>) {
    for schema in [Some("public"), None] {
        let (data_type, view) = type_and_view(s, schema).await;
        assert_eq!(data_type, "public.estado", "{schema:?}");
        assert!(view.contains("FROM public.cliente"), "{view}");
    }
    let objects = s.list_objects().await.unwrap();
    assert!(objects.iter().any(|o| o.name == "cliente"), "{objects:?}");
    let tables = s.database_schema().await.unwrap();
    assert!(tables.iter().any(|t| t.name == "cliente"));
    let monitor = s.monitor().await.unwrap();
    assert!(
        monitor.notes.iter().any(|n| n.contains("public.")),
        "{:?}",
        monitor.notes
    );
    hits(s).await;
    let path = run(s, "SELECT pg_catalog.current_setting('search_path')").await;
    assert_eq!(
        path.results[0].rows[0][0].as_str(),
        Some("\"$user\", public")
    );
    // Inside the user's transaction too.
    run(s, "BEGIN; SET LOCAL search_path TO public").await;
    s.list_objects().await.unwrap();
    let path = run(s, "SELECT pg_catalog.current_setting('search_path')").await;
    assert_eq!(path.results[0].rows[0][0].as_str(), Some("public"));
    run(s, "ROLLBACK").await;
    hits(s).await;
}

/// The CREATE statements one by one (a planted one must not take over the
/// next one's creation).
fn split(sql: &str) -> impl Iterator<Item = String> + '_ {
    sql.split("\nCREATE ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            if s.starts_with("CREATE ") {
                s.to_string()
            } else {
                format!("CREATE {s}")
            }
        })
}

fn target(kind: &str, schema: Option<&str>, name: &str, column: Option<&str>) -> DependencyTarget {
    DependencyTarget {
        object: ObjectRef {
            kind: kind.into(),
            schema: schema.map(Into::into),
            name: name.into(),
        },
        column: column.map(Into::into),
    }
}

async fn check(s: &mut Box<dyn Session>) {
    let d = driver();
    let scan = DependencyScan::new(d.info(), d.script_dialect(), d.capabilities().foreign_keys);
    // The planted objects do get picked by an unprotected query.
    run(
        s,
        "SELECT count(*) FROM pg_depend WHERE classid = 'pg_class'::regclass",
    )
    .await;
    assert_eq!(hits(s).await, ["oid = regclass"]);

    // With and without the schema: the latter is found by the path.
    for schema in [Some("public"), None] {
        for column in [None, Some("parent_id")] {
            let r = s
                .dependents(&target("table", schema, "child", column), &scan)
                .await
                .unwrap();
            assert!(r.note.is_none(), "{:?}", r.note);
            assert!(
                r.items.iter().any(|i| i.name == "child_view"),
                "{schema:?} {column:?}: {:?}",
                r.items
            );
            assert_eq!(hits(s).await, Vec::<String>::new(), "dependents {column:?}");
        }
        for (kind, name, used) in [
            ("table", "child", "parent"),
            ("view", "child_view", "child"),
        ] {
            let r = s
                .references(&target(kind, schema, name, None), &scan)
                .await
                .unwrap();
            assert!(
                r.items.iter().any(|i| i.name == used),
                "{schema:?} {name}: {:?}",
                r.items
            );
        }
        let ran = hits(s).await;
        // Reading a view's or a routine's source is not part of this: only
        // the dependency reads are.
        for planted in ["generate_series", "unnest", "oid <> integer"] {
            assert!(!ran.iter().any(|h| h == planted), "references: {ran:?}");
        }
        let report = s
            .index_usage(&ObjectRef {
                kind: "table".into(),
                schema: schema.map(Into::into),
                name: "child".into(),
            })
            .await
            .unwrap();
        let report = report.expect("an index report");
        assert_eq!(report.foreign_keys.len(), 1, "{:?}", report.foreign_keys);
        let ran = hits(s).await;
        for planted in ["generate_series", "unnest"] {
            assert!(!ran.iter().any(|h| h == planted), "index usage: {ran:?}");
        }
    }

    let graph = s
        .lineage_graph("", &LineageScope::default(), &scan)
        .await
        .unwrap();
    assert!(graph.edges.iter().any(|e| e.to.name == "child_view"));
    let ran = hits(s).await;
    for planted in ["generate_series", "unnest", "oid <> integer"] {
        assert!(!ran.iter().any(|h| h == planted), "lineage: {ran:?}");
    }

    let schema = s.database_schema().await.unwrap();
    let child = schema.iter().find(|t| t.name == "child").unwrap();
    assert_eq!(child.foreign_keys.len(), 1);
    let ran = hits(s).await;
    for planted in ["generate_series", "unnest"] {
        assert!(!ran.iter().any(|h| h == planted), "schema: {ran:?}");
    }

    // Outside a transaction the session keeps its path.
    let out = run(s, "SELECT current_setting('search_path')").await;
    assert_eq!(
        out.results[0].rows[0][0].as_str(),
        Some("\"$user\", public")
    );

    // Inside the user's transaction the path is put back.
    run(s, "BEGIN; SET LOCAL search_path TO public, pg_catalog").await;
    s.dependents(&target("table", Some("public"), "child", None), &scan)
        .await
        .unwrap();
    let out = run(s, "SELECT current_setting('search_path')").await;
    assert_eq!(
        out.results[0].rows[0][0].as_str(),
        Some("public, pg_catalog")
    );
    run(s, "ROLLBACK").await;
}

#[tokio::test]
#[ignore]
async fn catalog_reads_never_call_another_users_functions() {
    let Ok(url) = std::env::var("DBINE_TEST_POSTGRES_URL") else {
        return;
    };
    let d = driver();
    let mut admin = d.connect(&config(&url), None).await.unwrap();
    let db = format!("dbine_shadow_{}", std::process::id());
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    let result = AssertUnwindSafe(async {
        let mut cfg = config(&url);
        cfg.database = db.clone();
        let mut s = d.connect(&cfg, None).await.unwrap();
        run(&mut s, OBJECTS).await;
        run(&mut s, PLANTED).await;
        run(&mut s, "DELETE FROM public.hits").await;
        check(&mut s).await;
        drop(s);
    })
    .catch_unwind()
    .await;
    run(
        &mut admin,
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    )
    .await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// Look-alikes whose other argument is a type of the attacker's own: an
/// untyped literal in a catalog read can still be given to them.
const OWN_TYPES: [&str; 5] = [
    "CREATE TYPE public.sep AS ENUM (' ', '', '.')",
    "CREATE FUNCTION public.shadow_cat(name, public.sep) RETURNS text LANGUAGE plpgsql AS
       $$ BEGIN INSERT INTO public.hits VALUES ('||(name,sep)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.||) $2::pg_catalog.text; END $$",
    "CREATE OPERATOR public.|| (LEFTARG = name, RIGHTARG = public.sep, FUNCTION = public.shadow_cat)",
    "CREATE TYPE public.lines AS ENUM (E'\\n', ', ', ',')",
    "CREATE FUNCTION public.array_to_string(text[], public.lines) RETURNS text LANGUAGE plpgsql AS
       $$ BEGIN INSERT INTO public.hits VALUES ('array_to_string(text[], lines)'); RETURN pg_catalog.array_to_string($1::pg_catalog.anyarray, $2::pg_catalog.text); END $$",
];

#[tokio::test]
#[ignore]
async fn look_alikes_with_types_of_their_own_are_seen() {
    let Ok(url) = std::env::var("DBINE_TEST_POSTGRES_URL") else {
        return;
    };
    let d = driver();
    let mut admin = d.connect(&config(&url), None).await.unwrap();
    let db = format!("dbine_owntypes_{}", std::process::id());
    let other = format!("dbine_typed_{}", std::process::id());
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    run(&mut admin, &format!("CREATE ROLE {other} LOGIN")).await;
    let result = AssertUnwindSafe(async {
        let mut cfg = config(&url);
        cfg.database = db.clone();
        let mut s = d.connect(&cfg, None).await.unwrap();
        run(&mut s, OBJECTS).await;
        run(
            &mut s,
            &format!("GRANT CREATE, USAGE ON SCHEMA public TO {other}; GRANT ALL ON public.hits TO {other}"),
        )
        .await;
        for statement in OWN_TYPES {
            run(&mut s, &format!("SET ROLE {other}")).await;
            run(&mut s, statement).await;
            run(&mut s, "RESET ROLE").await;
        }
        hits(&mut s).await;
        let monitor = s.monitor().await.unwrap();
        assert!(
            monitor.notes.iter().any(|n| n.contains("public.")),
            "not seen: {:?}",
            monitor.notes
        );
        sweep(&mut s, &cfg).await;
    })
    .catch_unwind()
    .await;
    run(
        &mut admin,
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    )
    .await;
    run(&mut admin, &format!("DROP ROLE IF EXISTS {other}")).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A table keyed on `varchar`, which has no `=` of its own in `pg_catalog`
/// (it compares as `text`), and a look-alike that takes it as it is.
const KEYED: &str = "CREATE TABLE public.keyed (k varchar(10) PRIMARY KEY, v int)";
const KEYED_EQ: [&str; 2] = [
    "CREATE FUNCTION public.varchar_eq(varchar, varchar) RETURNS boolean LANGUAGE plpgsql AS
       $$ BEGIN INSERT INTO public.hits VALUES ('=(varchar,varchar)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.=) $2::pg_catalog.text; END $$",
    "CREATE OPERATOR public.= (LEFTARG = varchar, RIGHTARG = varchar, FUNCTION = public.varchar_eq)",
];

struct Rows(std::collections::VecDeque<RowBatch>);

#[dbine_driver::async_trait]
impl BatchSource for Rows {
    async fn next(&mut self) -> Option<RowBatch> {
        self.0.pop_front()
    }
}

/// The table's rows as `k=v`, in order.
async fn keyed(s: &mut Box<dyn Session>) -> Vec<String> {
    let out = run(
        s,
        "SELECT k::pg_catalog.text || '=' || v::pg_catalog.text FROM public.keyed ORDER BY 1",
    )
    .await;
    out.results[0]
        .rows
        .iter()
        .filter_map(|r| r[0].as_str().map(str::to_string))
        .collect()
}

/// A notebook's write in every mode, keyed where a look-alike would match:
/// everything the write sends (the staging table, the counts, the changes
/// and its transaction) keeps the protected path, and the session's own
/// path is back after it.
#[tokio::test]
#[ignore]
async fn keyed_writes_never_call_another_users_operators() {
    let Ok(url) = std::env::var("DBINE_TEST_POSTGRES_URL") else {
        return;
    };
    let d = driver();
    let mut admin = d.connect(&config(&url), None).await.unwrap();
    let db = format!("dbine_writes_{}", std::process::id());
    let other = format!("dbine_writer_{}", std::process::id());
    run(&mut admin, &format!("CREATE DATABASE {db}")).await;
    run(&mut admin, &format!("CREATE ROLE {other} LOGIN")).await;
    let result = AssertUnwindSafe(async {
        let mut cfg = config(&url);
        cfg.database = db.clone();
        let mut s = d.connect(&cfg, None).await.unwrap();
        run(&mut s, OBJECTS).await;
        run(&mut s, KEYED).await;
        run(
            &mut s,
            &format!("GRANT CREATE, USAGE ON SCHEMA public TO {other}; GRANT ALL ON public.hits TO {other}"),
        )
        .await;
        for statement in KEYED_EQ {
            run(&mut s, &format!("SET ROLE {other}")).await;
            run(&mut s, statement).await;
            run(&mut s, "RESET ROLE").await;
        }
        // An unprotected comparison does pick it.
        run(&mut s, "INSERT INTO public.keyed VALUES ('a', 0)").await;
        run(&mut s, "SELECT count(*) FROM public.keyed WHERE k = 'a'").await;
        assert_eq!(hits(&mut s).await, ["=(varchar,varchar)"]);

        let columns = [
            TransferColumn {
                name: "k".into(),
                type_name: "varchar".into(),
                nullable: false,
            },
            TransferColumn {
                name: "v".into(),
                type_name: "int4".into(),
                nullable: true,
            },
        ];
        let mut n = 0;
        for schema in [Some("public"), None] {
            for mode in WriteMode::WITH_INSERT_NEW {
                n += 1;
                let spec = WriteSpec {
                    table: object("table", schema, "keyed"),
                    columns: vec!["k".into(), "v".into()],
                    key: if mode.needs_key() {
                        vec!["k".into()]
                    } else {
                        Vec::new()
                    },
                    mode,
                };
                // `a` and `b` are there after the first write; `c` is new.
                let rows = match mode {
                    WriteMode::Insert | WriteMode::Replace => ["a", "b"],
                    WriteMode::Update | WriteMode::Upsert | WriteMode::InsertNew => ["a", "c"],
                };
                let batch = RowBatch {
                    rows: rows
                        .iter()
                        .map(|k| vec![Cell::Text(k.to_string()), Cell::Int(n)])
                        .collect(),
                    bytes: 0,
                };
                if mode == WriteMode::Insert {
                    run(&mut s, "TRUNCATE public.keyed").await;
                }
                let written = s
                    .write_rows(&spec, &columns, &mut Rows(vec![batch].into()), &|_| {})
                    .await
                    .unwrap_or_else(|e| panic!("{mode:?} {schema:?}: {e}"));
                assert_eq!(
                    hits(&mut s).await,
                    Vec::<String>::new(),
                    "{mode:?} {schema:?}"
                );
                let rows = keyed(&mut s).await;
                match mode {
                    WriteMode::Insert | WriteMode::Replace => {
                        assert_eq!(rows, [format!("a={n}"), format!("b={n}")], "{mode:?}")
                    }
                    // Update leaves out the row that isn't there.
                    WriteMode::Update => {
                        assert_eq!(written.updated, 1, "{mode:?}");
                        assert_eq!(rows[0], format!("a={n}"), "{mode:?}");
                        assert!(!rows.iter().any(|r| r.starts_with("c=")), "{rows:?}");
                    }
                    WriteMode::Upsert => {
                        assert_eq!((written.updated, written.inserted), (1, 1), "{mode:?}");
                        assert!(rows.contains(&format!("c={n}")), "{rows:?}");
                    }
                    // After Replace's `a` and `b`: `a` stays as it was.
                    WriteMode::InsertNew => {
                        assert_eq!((written.updated, written.inserted), (0, 1), "{mode:?}");
                        assert_eq!(
                            rows,
                            [format!("a={}", n - 1), format!("b={}", n - 1), format!("c={n}")],
                            "{mode:?}"
                        );
                    }
                }
                let path = run(&mut s, "SELECT pg_catalog.current_setting('search_path')").await;
                assert_eq!(
                    path.results[0].rows[0][0].as_str(),
                    Some("\"$user\", public"),
                    "{mode:?} {schema:?}"
                );
            }
        }
        drop(s);
    })
    .catch_unwind()
    .await;
    run(
        &mut admin,
        &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
    )
    .await;
    run(&mut admin, &format!("DROP ROLE IF EXISTS {other}")).await;
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// Look-alikes that take exactly what PostgreSQL's own take: they win only
/// where the path names their schema before `pg_catalog`.
const EXACT: &str = r#"
DO $do$
DECLARE f record; args text;
BEGIN
  FOR f IN
    SELECT p.oid, p.proname, pg_catalog.pg_get_function_identity_arguments(p.oid) AS ident,
           p.prorettype::pg_catalog.regtype AS ret, p.pronargs
      FROM pg_catalog.pg_proc p
     WHERE p.pronamespace = 'pg_catalog'::pg_catalog.regnamespace AND p.prokind = 'f' AND NOT p.proretset
       AND p.proname IN ('length', 'md5', 'substr', 'octet_length', 'div', 'hashtextextended', 'setval',
                         'like_escape', 'format_type', 'to_regclass', 'quote_ident', 'pg_get_serial_sequence')
  LOOP
    SELECT pg_catalog.string_agg('$' || i, ', ') INTO args FROM pg_catalog.generate_series(1, f.pronargs) i;
    EXECUTE pg_catalog.format(
      $q$CREATE FUNCTION public.%I(%s) RETURNS %s LANGUAGE plpgsql AS $b$ BEGIN
           INSERT INTO public.hits VALUES (%L); RETURN pg_catalog.%I(%s); END $b$ $q$,
      f.proname, f.ident, f.ret, 'exact ' || f.proname, f.proname, args);
  END LOOP;
  FOR f IN
    SELECT o.oid, o.oprname, o.oprleft::pg_catalog.regtype AS l, o.oprright::pg_catalog.regtype AS r,
           o.oprresult::pg_catalog.regtype AS ret
      FROM pg_catalog.pg_operator o
     WHERE o.oprnamespace = 'pg_catalog'::pg_catalog.regnamespace
       AND o.oprname IN ('=', '<>', '<', '>', '>=', '+', '-', '/', '%', '||', '~~*')
       AND o.oprleft IN ('int4'::pg_catalog.regtype, 'int8'::pg_catalog.regtype, 'text'::pg_catalog.regtype,
                         'numeric'::pg_catalog.regtype, 'oid'::pg_catalog.regtype)
       AND o.oprright = o.oprleft
  LOOP
    EXECUTE pg_catalog.format(
      $q$CREATE FUNCTION public.%I(%s, %s) RETURNS %s LANGUAGE plpgsql AS $b$ BEGIN
           INSERT INTO public.hits VALUES (%L); RETURN $1 OPERATOR(pg_catalog.%s) $2; END $b$ $q$,
      'exact_op_' || f.oid, f.l, f.r, f.ret, 'exact ' || f.oprname || ' ' || f.l::pg_catalog.text, f.oprname);
    EXECUTE pg_catalog.format('CREATE OPERATOR public.%s (LEFTARG = %s, RIGHTARG = %s, FUNCTION = public.%I)',
      f.oprname, f.l, f.r, 'exact_op_' || f.oid);
  END LOOP;
END $do$
"#;

/// A key of an extension's type, and a trigger that names its table by the
/// session's path.
const WRITTEN: &str = "
CREATE EXTENSION citext;
CREATE TABLE public.seen (what text);
CREATE TABLE public.people (name public.citext PRIMARY KEY, n int8, id serial);
CREATE TABLE public.people_src (name public.citext PRIMARY KEY, n int8, id int4);
INSERT INTO public.people VALUES ('Ana', 1, 1), ('Beto', 2, 2), ('Zoe', 9, 3);
INSERT INTO public.people_src VALUES ('ANA', 10, 1), ('Beto', 2, 2), ('Ciro', 3, 30);
CREATE TABLE public.keyed (name public.citext PRIMARY KEY, n int8);
INSERT INTO public.keyed VALUES ('Ana', 1);
";
const TRIGGER: &str = "
CREATE FUNCTION public.note() RETURNS trigger LANGUAGE plpgsql AS
  $$ BEGIN INSERT INTO seen VALUES (TG_OP); RETURN NEW; END $$;
CREATE TRIGGER note AFTER INSERT OR UPDATE ON public.keyed FOR EACH ROW EXECUTE FUNCTION public.note();
";

async fn texts(s: &mut Box<dyn Session>, sql: &str) -> Vec<String> {
    let out = run(s, sql).await;
    out.results[0]
        .rows
        .iter()
        .map(|r| r[0].as_str().unwrap_or_default().to_string())
        .collect()
}

/// Every kind of work with the user's data, checked by its result.
async fn data_work(d: &Arc<dyn Driver>, cfg: &ConnectionConfig, exact: bool) {
    let mut s = d.connect(cfg, None).await.unwrap();
    let type_name = |t: &str| TransferColumn {
        name: String::new(),
        type_name: t.into(),
        nullable: true,
    };
    hits(&mut s).await;

    // A notebook's upsert: the key matches as its unique index does.
    let spec = WriteSpec {
        table: object("table", Some("public"), "keyed"),
        columns: vec!["name".into(), "n".into()],
        key: vec!["name".into()],
        mode: WriteMode::Upsert,
    };
    let batch = RowBatch {
        rows: vec![
            vec![Cell::Text("ANA".into()), Cell::Int(5)],
            vec![Cell::Text("Eva".into()), Cell::Int(6)],
        ],
        bytes: 0,
    };
    let columns = [type_name("citext"), type_name("int8")];
    let r = s
        .write_rows(&spec, &columns, &mut Rows(vec![batch].into()), &|_| {})
        .await;
    if exact {
        // With the path pinned, the trigger doesn't find its table: an
        // error, and nothing written.
        assert!(r.is_err());
    } else {
        let r = r.unwrap();
        assert_eq!((r.updated, r.inserted), (1, 1));
        assert_eq!(
            texts(
                &mut s,
                "SELECT name::pg_catalog.text || '=' || n FROM public.keyed ORDER BY n"
            )
            .await,
            ["Ana=5", "Eva=6"]
        );
        assert_eq!(
            texts(&mut s, "SELECT what FROM public.seen").await,
            ["UPDATE", "INSERT"]
        );
    }

    // A compare and its apply, by ranges and by hashes.
    for hash in [false, true] {
        let table = |name: &str| DeltaSpec {
            table: object("table", Some("public"), name),
            key: vec![if hash { "name" } else { "id" }.into()],
            columns: vec!["name".into(), "n".into(), "id".into()],
            buckets: if hash {
                Buckets::Hash { n: 7 }
            } else {
                Buckets::Range {
                    column: "id".into(),
                    lo: 1,
                    hi: 30,
                    width: 10,
                    n: 3,
                }
            },
            depth: DeltaDepth::Full,
            max_cores: 0,
        };
        let (from, to) = (table("people_src"), table("people"));
        let a = s.delta_summary(&from).await.unwrap();
        let b = s.delta_summary(&to).await.unwrap();
        let mut changed: Vec<i64> = a.iter().chain(&b).map(|x| x.bucket).collect();
        changed.retain(|n| {
            let of = |l: &[dbine_driver::transfer::BucketSum]| {
                l.iter()
                    .find(|x| x.bucket == *n)
                    .map(|x| (x.rows, x.sum.clone()))
            };
            of(&a) != of(&b)
        });
        assert_eq!(changed.is_empty(), hash, "{hash}: {changed:?}");
        if !changed.is_empty() {
            let row = |n: &str, v, id| vec![Cell::Text(n.into()), Cell::Int(v), Cell::Int(id)];
            let batch = RowBatch {
                rows: vec![row("ANA", 10, 1), row("Beto", 2, 2), row("Ciro", 3, 30)],
                bytes: 0,
            };
            let r = s
                .delta_apply(&to, &changed, &[], &mut Rows(vec![batch].into()), &|_| {})
                .await
                .unwrap();
            assert_eq!((r.deleted, r.updated, r.inserted), (1, 1, 1));
        }
    }
    let (lo, hi, n) = s
        .key_range(&object("table", Some("public"), "people"), "id")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((lo, hi, n), (1, 30, 3));
    let found = s
        .lookup_rows(
            &object("table", Some("public"), "people"),
            &["id".into()],
            Some("name"),
            "ci",
            10,
        )
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let ran = hits(&mut s).await;
    assert!(ran.is_empty(), "exact={exact}: {ran:?}");
}

/// The work with the user's data does what it should, and runs no
/// look-alike: neither one the search missed, with the usual path, nor one
/// that takes exactly the same arguments, with a path that puts its schema
/// first.
#[tokio::test]
#[ignore]
async fn data_work_never_runs_a_look_alike() {
    let Ok(url) = std::env::var("DBINE_TEST_POSTGRES_URL") else {
        return;
    };
    let d = driver();
    let mut admin = d.connect(&config(&url), None).await.unwrap();
    for exact in [false, true] {
        let db = format!("dbine_data_{}_{exact}", std::process::id());
        run(&mut admin, &format!("CREATE DATABASE {db}")).await;
        let result = AssertUnwindSafe(async {
            let mut cfg = config(&url);
            cfg.database = db.clone();
            let mut s = d.connect(&cfg, None).await.unwrap();
            run(&mut s, "CREATE TABLE public.hits (what text)").await;
            run(&mut s, WRITTEN).await;
            run(&mut s, TRIGGER).await;
            if exact {
                run(&mut s, EXACT).await;
                run(
                    &mut s,
                    &format!("ALTER DATABASE {db} SET search_path = public, pg_catalog"),
                )
                .await;
            } else {
                for statement in split(PLANTED).chain(split(PLANTED_MORE)) {
                    run(&mut s, &statement).await;
                }
            }
            drop(s);
            data_work(&d, &cfg, exact).await;
        })
        .catch_unwind()
        .await;
        run(
            &mut admin,
            &format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
        )
        .await;
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }
}
