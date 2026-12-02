//! The step limited to `ventas` (as each engine lists it), against what
//! its code names, engine by engine.

use super::*;

fn on_list(id: &str, allowed: &[&str], code: &str) -> Scope {
    let d = dbine_drivers::find(id).unwrap_or_else(|| panic!("no driver {id}"));
    let allowed: Vec<String> = allowed.iter().map(|a| a.to_string()).collect();
    check(d.info(), &d.script_dialect(), &allowed, code)
}

fn on(id: &str, code: &str) -> Scope {
    on_list(id, &["ventas"], code)
}

fn outside(db: &str) -> Scope {
    Scope::Outside(db.into())
}

#[track_caller]
fn all(id: &str, allowed: &[&str], want: Scope, codes: &[&str]) {
    for code in codes {
        assert_eq!(on_list(id, allowed, code), want, "{id}: {code}");
    }
}

#[test]
fn scope_mysql() {
    all(
        "mysql",
        &["ventas"],
        outside("rrhh"),
        &[
            "SELECT * FROM rrhh.empleados",
            "select * from `rrhh`.`empleados`",
            "SELECT e.* FROM ventas.t AS e JOIN rrhh.empleados x ON e.id = x.id",
            "SELECT * FROM ventas.t, rrhh.empleados",
            "SELECT * FROM t AS a, rrhh.empleados",
            "SELECT (SELECT max(id) FROM rrhh.t) AS m FROM ventas.t",
            "SELECT * FROM t WHERE id IN (SELECT id FROM rrhh.t)",
            "USE rrhh",
            "use `rrhh`",
            "DROP DATABASE rrhh",
            "CREATE SCHEMA IF NOT EXISTS rrhh",
            "SHOW COLUMNS FROM rrhh.empleados",
            "LOCK TABLES ventas.a READ, rrhh.t WRITE",
            "CREATE TABLE ventas.x LIKE rrhh.t",
            "RENAME TABLE ventas.a TO rrhh.a",
            "CREATE TRIGGER tr AFTER INSERT ON rrhh.t FOR EACH ROW SET @a = 1",
            "GRANT SELECT ON rrhh.* TO u",
            "SELECT rrhh.f(1)",
            "INSERT INTO rrhh.t (a) VALUES (1)",
            "UPDATE ventas.t a, rrhh.t b SET a.x = b.x WHERE a.id = b.id",
            "DELETE FROM rrhh.t WHERE id = 1",
            "SELECT 1; SELECT * FROM rrhh.t",
        ],
    );
    all(
        "mysql",
        &["ventas"],
        Scope::Inside,
        &[
            "SELECT * FROM ventas.t",
            "SELECT * FROM t",
            "select e.nombre, x.total from ventas.empleados as e join t x on e.id = x.id where e.id in (select id from t)",
            "SELECT a AS x, t.b FROM t",
            "SELECT EXTRACT(YEAR FROM o.fecha), TRIM(BOTH ' ' FROM o.nombre) FROM ventas.o",
            "SELECT @@session.sql_mode, 1.5",
            "INSERT INTO t (a) VALUES (1) ON DUPLICATE KEY UPDATE t.a = VALUES(a)",
            "UPDATE ventas.t SET t.a = 1 WHERE t.b = 2",
            "SELECT * FROM t USE INDEX (i) WHERE t.a = 1",
            "USE ventas",
            "SELECT database() AS db, 'rrhh.t' AS s -- rrhh.t",
            "SELECT * FROM t ORDER BY t.a DESC, t.b",
        ],
    );
    all(
        "mysql",
        &["ventas"],
        Scope::Unsure,
        &[
            "PREPARE s FROM 'SELECT * FROM rrhh.t'",
            // An alias named like the database, in an object's place.
            "SELECT * FROM t AS rrhh, rrhh.empleados",
            "SHOW TABLES FROM rrhh",
            "CREATE TABLE f (a int) ENGINE=FEDERATED CONNECTION='mysql://h/rrhh/t'",
        ],
    );
}

/// MySQL's and MariaDB's versioned comments run on the server: their text
/// is read as code. One that can't be opened cleanly, or TiDB's own kind,
/// goes to the user.
#[test]
fn scope_versioned_comments() {
    for id in ["mysql", "mariadb", "tidb"] {
        all(
            id,
            &["ventas"],
            outside("rrhh"),
            &[
                "SELECT /*! * FROM rrhh.empleados */",
                "/*!DELETE FROM rrhh.empleados*/",
                "SELECT 1 /*!50000 , (SELECT 1 FROM rrhh.t) */",
                "SELECT * FROM t /*!50000 , rrhh.t */ WHERE t.a = 1",
                "SELECT * FROM t /*M!100101 , rrhh.t */",
                "/*!50000 USE rrhh */",
            ],
        );
        all(
            id,
            &["ventas"],
            Scope::Inside,
            &[
                "SELECT /*+ MAX_EXECUTION_TIME(1000) */ * FROM t",
                "SELECT '/*! rrhh.t */' FROM ventas.t",
            ],
        );
        all(
            id,
            &["ventas"],
            Scope::Unsure,
            &[
                // Whether the server runs a block depends on its version
                // and kind, so nothing opened reads as surely inside.
                "/*!40101 SET NAMES utf8 */",
                "SELECT /*! STRAIGHT_JOIN */ * FROM ventas.t",
                "SELECT 1 /*!50000 , 2 */, '/*! rrhh.t */'",
                // Words in a block the server skips must not hide a name
                // it runs.
                "/*M!999999 (TABLE */ SELECT * FROM rrhh.empleados",
                "SELECT * FROM /*M! where */ rrhh.empleados",
                "SELECT * FROM /*!99999 where */ rrhh.empleados",
                "SELECT * FROM t, /*!99999 where */ rrhh.empleados",
                "/*!99999 (TABLE */ SELECT * FROM /*! rrhh.t */",
                // TiDB runs its own kind.
                "SELECT /*T! * FROM rrhh.empleados */ 1",
                "SELECT /*T![clustered_index] * FROM rrhh.empleados */ 1",
                // A comment inside: the server ends the block elsewhere.
                "SELECT 1 /*! , 2 /* x */ , (SELECT 1 FROM rrhh.t) */",
                // The server's version digits stop sooner than DBine's.
                "SELECT * FROM /*!5000012ventas.t */ x",
                // No end.
                "SELECT 1 /*! , 2",
            ],
        );
    }
}

/// Other engines read `/*! … */` as a plain comment: what it holds must
/// not change how the reader places the code the server runs.
#[test]
fn scope_versioned_comments_elsewhere() {
    for (id, code) in [
        ("sqlserver", "/*! (x */ SELECT * FROM rrhh.dbo.empleados"),
        ("sqlserver", "SELECT * FROM /*! where */ rrhh.dbo.empleados"),
        ("sqlserver", "/*! (x */ DELETE FROM rrhh.dbo.t"),
        ("clickhouse", "SELECT * FROM /*! where */ rrhh.empleados"),
        ("postgres", "/*! (x */ SELECT * FROM rrhh.public.t"),
    ] {
        assert_ne!(on(id, code), Scope::Inside, "{id}: {code}");
    }
}

/// InfluxQL runs a `USE db` line as its own unit, with no `;`: a SHOW on
/// the next line still starts a statement.
#[test]
fn scope_influxql_show_after_use_line() {
    for code in [
        "USE ventas\nSHOW MEASUREMENTS ON rrhh",
        "USE ventas\nSHOW TAG VALUES ON rrhh WITH KEY = host",
        "USE ventas\nSHOW SERIES ON rrhh",
    ] {
        assert_ne!(on("influxdb1", code), Scope::Inside, "{code}");
    }
    assert_eq!(on("influxdb1", "SHOW MEASUREMENTS ON rrhh"), Scope::Unsure);
    assert_eq!(
        on("influxdb1", "SHOW MEASUREMENTS ON ventas"),
        Scope::Inside
    );
    assert_eq!(
        on("influxdb1", "USE ventas\nSHOW MEASUREMENTS ON ventas"),
        Scope::Inside
    );
    assert_eq!(
        on("influxdb1", "USE ventas\nUSE rrhh\nSELECT * FROM cpu"),
        outside("rrhh")
    );
    assert_ne!(
        on(
            "influxdb1",
            "USE ventas\n-- next\n\nUSE ventas\nSHOW SERIES ON rrhh"
        ),
        Scope::Inside
    );
}

/// `show` in the middle of a statement is a name (an alias), not a new
/// statement: the tables after it are still read as tables.
#[test]
fn scope_show_as_an_alias() {
    assert_eq!(
        on(
            "sqlserver",
            "SELECT * FROM ventas.dbo.a show, (rrhh.dbo.empleados CROSS JOIN ventas.dbo.b)"
        ),
        outside("rrhh")
    );
    for (id, code) in [
        (
            "sqlserver",
            "SELECT * FROM dbo.a AS show, (rrhh.dbo.t CROSS JOIN dbo.b)",
        ),
        ("trino", "SELECT * FROM ventas.s.a show, (rrhh.s.t)"),
        ("databricks", "SELECT * FROM ventas.s.a show, (rrhh.s.t)"),
    ] {
        assert_ne!(on(id, code), Scope::Inside, "{id}: {code}");
    }
}

/// A FROM clause's tables, after a join's condition or inside parentheses.
#[test]
fn scope_from_lists() {
    all(
        "mysql",
        &["ventas"],
        outside("rrhh"),
        &[
            "SELECT * FROM a JOIN b ON a.id=b.id, rrhh.t",
            "SELECT * FROM a JOIN b ON a.id = b.id AND a.x IN (1, 2), rrhh.t",
            "SELECT * FROM (t, rrhh.t)",
            "SELECT * FROM ((t, rrhh.t))",
            "SELECT * FROM a, (b, rrhh.t)",
            "SELECT * FROM a JOIN b USING (x), rrhh.t",
            "SELECT * FROM a STRAIGHT_JOIN b ON a.id = b.id, rrhh.t",
            "SELECT * FROM t USE INDEX (i), rrhh.t",
            "SELECT * FROM a JOIN b ON a.id = b.id, rrhh.t WHERE a.x = 1",
            "SELECT * FROM a JOIN b ON a.id = b.id AND EXISTS (SELECT 1 FROM c), rrhh.t",
            "SELECT * FROM a JOIN b ON CASE WHEN a.x = 1 THEN 1 END = 1, rrhh.t",
            "SELECT * FROM a FORCE INDEX (i), rrhh.t",
            "SELECT * FROM a, (SELECT 1) AS y, rrhh.t",
            "SELECT * FROM a JOIN b ON a.id = b.id\nWHERE a.x IN (SELECT c.x FROM c JOIN d ON c.id = d.id, rrhh.t)",
            "UPDATE a JOIN b ON a.id = b.id, rrhh.t SET a.x = 1",
            "DELETE a FROM a JOIN b ON a.id = b.id, rrhh.t",
            "DROP TABLE IF EXISTS a, rrhh.t",
            "CREATE TABLE IF NOT EXISTS rrhh.t (a int)",
            "DROP VIEW a, rrhh.v",
        ],
    );
    all(
        "sqlserver",
        &["ventas"],
        outside("rrhh"),
        &[
            "SELECT * FROM a JOIN b ON a.id=b.id, rrhh.dbo.t",
            "SELECT * FROM (t, rrhh.dbo.t)",
            "SELECT * FROM a JOIN b USING (x), rrhh.dbo.t",
            "SELECT * FROM dbo.t WITH (NOLOCK), rrhh.dbo.t",
            "SELECT * FROM a JOIN b ON a.id = b.id\nSELECT * FROM c JOIN d ON c.id = d.id, rrhh.dbo.t",
        ],
    );
    all(
        "mysql",
        &["ventas"],
        Scope::Inside,
        &[
            "SELECT * FROM a JOIN b ON a.id = b.id WHERE a.x = 1 AND b.y = 2",
            "SELECT a.x, b.y FROM a JOIN b ON a.id = b.id, c WHERE c.z = a.z ORDER BY a.x, b.y",
            "SELECT * FROM a JOIN b ON a.id = b.id GROUP BY a.x, b.y HAVING count(a.z) > 1",
            "SELECT x.a, x.b FROM (SELECT t.a, t.b FROM t) x",
            "SELECT * FROM t WHERE (t.a, t.b) IN ((1, 2), (3, 4))",
            "SELECT * FROM a JOIN b ON a.id = b.id LIMIT 1, 2",
            "SELECT * FROM a JOIN b ON a.id = b.id UNION SELECT c.x, c.y FROM c",
        ],
    );
    all(
        "sqlserver",
        &["ventas"],
        Scope::Inside,
        &[
            "SELECT a.x, b.y FROM dbo.a a JOIN dbo.b b ON a.id = b.id WHERE a.x = 1",
            "SELECT * FROM dbo.t WITH (NOLOCK) WHERE t.a = 1",
            "SELECT * FROM ventas.dbo.a a JOIN b ON a.id = b.id, ventas.dbo.c",
        ],
    );
    // ClickHouse's ARRAY JOIN lists arrays, not tables.
    assert_eq!(
        on(
            "clickhouse",
            "SELECT a, b FROM ventas.t ARRAY JOIN n.a AS a, n.b AS b"
        ),
        Scope::Inside
    );
    // Where the reader can't tell a table's place from a column's, a name
    // that may hold a database waits for the user.
    assert_eq!(on("mysql", "(rrhh.t)"), Scope::Unsure);
    assert_eq!(on("sqlserver", "(rrhh.dbo.t)"), Scope::Unsure);
}

/// Redis: each line read as the driver reads it, quotes and escapes off.
#[test]
fn scope_redis_quoted_commands() {
    let redis = |code: &str| on_list("redis", &["db0"], code);
    for code in [
        "\"SELECT\" 3\nGET k",
        "'select' 3\nGET k",
        "SEL\"ECT\" 3",
        "\"\\x53ELECT\" 3",
        "SELECT \"3\"",
        "  select   '3'  # a comment",
    ] {
        assert_eq!(redis(code), outside("db3"), "{code}");
    }
    assert_eq!(redis("\"MOVE\" k 2"), outside("db2"));
    assert_eq!(redis("'SWAPDB' 0 1"), outside("db1"));
    assert_eq!(redis("COPY a b \"db\" 5"), outside("db5"));
    assert_eq!(redis("copy db b DB 5"), outside("db5"));
    // RESET is SELECT 0.
    assert_eq!(on_list("redis", &["db3"], "RESET\nGET k"), outside("db0"));
    for code in [
        "\"EVAL\" \"return 1\" 0",
        "'evalsha' abc 0",
        "\"FCALL\" f 0",
        "FLUSHALL",
        // Lines the driver doesn't parse.
        "SELECT \"3",
        "\"SELECT\"3",
    ] {
        assert_eq!(redis(code), Scope::Unsure, "{code}");
    }
    for code in [
        "GET \"SELECT 3\"",
        "SET k 'MOVE k 2'",
        "# SELECT 3",
        "GET k # SELECT 3",
        "SELECT 0",
        "\"select\" \"0\"",
    ] {
        assert_eq!(redis(code), Scope::Inside, "{code}");
    }
}

/// MongoDB: `use` wherever the shell parser starts a unit.
#[test]
fn scope_mongo_use_anywhere() {
    for code in [
        "db.t.find({}); use rrhh\ndb.empleados.find({})",
        "db.t.find({}) use rrhh",
        "/**/use rrhh",
        "/* x */ use rrhh\ndb.empleados.find({})",
        "db.t.find({}).limit(1); use 'rrhh'",
        "db.t.find().pretty use rrhh",
        "use rrhh;",
        "  use\t\"rrhh\"  ;  ",
        "db.t.find({ show : \"\n\" }) ; use rrhh",
        "db.t.find({ a: 'x;' }); use rrhh",
    ] {
        assert_eq!(on("mongodb", code), outside("rrhh"), "{code:?}");
    }
    for code in [
        "db.t.find({ use: 1 })",
        "db.t.find({ a: \"use rrhh\" })",
        "db.t.find({ a: /use rrhh/i })",
        "// use rrhh\ndb.t.find({})",
        "/* use rrhh */ db.t.find({})",
        "db.use.find({})",
        "use ventas\ndb.t.find({})",
        "db.t.find({}); use ventas",
    ] {
        assert_eq!(on("mongodb", code), Scope::Inside, "{code:?}");
    }
    for code in [
        // A string or regex that doesn't end, a `use` with more than a name.
        "db.t.find({ a: \"x })\nuse rrhh",
        "db.t.find({ a: /x })",
        "use ventas; db.t.find({})",
        // A `db` field written any way the parser reads it.
        "db.t.aggregate([{ $out: { db : \"rrhh\", coll: \"x\" } }])",
        "db.t.aggregate([{ $out: { \"d\\u0062\": \"rrhh\", coll: \"x\" } }])",
        "db.t.aggregate([{ $merge: { into: { db/**/: 'rrhh', coll: 'x' } } }])",
    ] {
        assert_eq!(on("mongodb", code), Scope::Unsure, "{code:?}");
    }
}

#[test]
fn scope_sql_server() {
    all(
        "sqlserver",
        &["ventas"],
        outside("rrhh"),
        &[
            "SELECT * FROM rrhh.dbo.empleados",
            "SELECT * FROM [rrhh].[dbo].[empleados]",
            "SELECT * FROM rrhh..empleados",
            "USE rrhh",
            "USE [rrhh]\nSELECT * FROM t",
            "SELECT 1\nUSE rrhh",
            "EXEC rrhh.dbo.p",
            "SELECT rrhh.dbo.f(1)",
            "CREATE INDEX i ON rrhh.dbo.t (c)",
            "SELECT a FROM t JOIN u ON t.id = u.id\nCREATE INDEX i ON rrhh.dbo.t (c)",
            "INSERT INTO ventas.dbo.t SELECT * FROM rrhh.dbo.empleados",
            "BACKUP DATABASE rrhh TO DISK = 'x'",
        ],
    );
    all(
        "sqlserver",
        &["ventas"],
        Scope::Inside,
        &[
            "SELECT * FROM dbo.t",
            "SELECT * FROM ventas.dbo.t",
            "SELECT TOP 10 e.nombre FROM dbo.empleados e WHERE e.id > 1",
            "SELECT TOP (10) e.nombre FROM dbo.empleados AS e",
            "EXEC dbo.usp_report @d = 1",
            "SELECT * FROM sys.tables",
            "USE ventas",
            "SELECT DB_NAME(), DATABASEPROPERTYEX('ventas', 'Status')",
        ],
    );
    all(
        "sqlserver",
        &["ventas"],
        Scope::Unsure,
        &[
            "EXEC sp_executesql N'SELECT * FROM rrhh.dbo.t'",
            "EXEC('SELECT * FROM ' + @db + '.dbo.t')",
            "EXEC (@sql)",
            "SELECT * FROM OPENROWSET('SQLNCLI', 'x', 'SELECT 1')",
            "SELECT * FROM OPENQUERY(srv, 'SELECT 1')",
            "SELECT * FROM srv.ventas.dbo.t",
            "EXECUTE AS USER = 'x'",
            "DBCC PAGE('rrhh', 1, 1, 3)",
        ],
    );
}

#[test]
fn scope_postgres() {
    // Two parts are schema.table; three only name the current database.
    all(
        "postgres",
        &["ventas"],
        Scope::Inside,
        &[
            "SELECT * FROM rrhh.empleados",
            "SELECT * FROM ventas.public.t",
            "SELECT * FROM t WHERE a::text = 'x'",
            "INSERT INTO t VALUES (1) ON CONFLICT (id) DO UPDATE SET a = excluded.a",
        ],
    );
    assert_eq!(
        on("postgres", "SELECT * FROM rrhh.public.empleados"),
        outside("rrhh")
    );
    all(
        "postgres",
        &["ventas"],
        Scope::Unsure,
        &[
            "SELECT * FROM dblink('dbname=rrhh', 'SELECT 1') AS t(a int)",
            "DO $$ BEGIN PERFORM 1; END $$",
            "CREATE FOREIGN TABLE f (a int) SERVER s",
            "CREATE SERVER s FOREIGN DATA WRAPPER postgres_fdw",
            "CREATE FUNCTION f() RETURNS int AS 'select 1' LANGUAGE sql",
            "CREATE FUNCTION f() RETURNS void AS $$ BEGIN EXECUTE 'SELECT 1'; END $$ LANGUAGE plpgsql",
        ],
    );
}

#[test]
fn scope_snowflake_databricks_trino() {
    all(
        "snowflake",
        &["VENTAS"],
        Scope::Inside,
        &[
            "select * from ventas.public.t",
            "select * from public.t",
            "select v:customer.name from t",
            "use schema analytics",
            "use warehouse w",
            "use ventas",
        ],
    );
    all(
        "snowflake",
        &["VENTAS"],
        outside("rrhh"),
        &[
            "select * from rrhh.public.t",
            "select * from rrhh..t",
            "use database rrhh",
            "use rrhh",
            "use schema rrhh.public",
            "show tables in database rrhh",
        ],
    );
    assert_eq!(
        on_list(
            "snowflake",
            &["VENTAS"],
            "select * from identifier('rrhh.public.t')"
        ),
        Scope::Unsure
    );
    assert_eq!(
        on("databricks", "SELECT * FROM rrhh.default.t"),
        outside("rrhh")
    );
    assert_eq!(on("databricks", "USE analytics"), Scope::Inside);
    assert_eq!(on("databricks", "USE CATALOG rrhh"), outside("rrhh"));
    assert_eq!(on("trino", "SELECT * FROM rrhh.s.t"), outside("rrhh"));
    assert_eq!(on("trino", "SELECT * FROM s.t"), Scope::Inside);
}

#[test]
fn scope_clickhouse_duckdb_oracle_bigquery() {
    assert_eq!(on("clickhouse", "SELECT * FROM rrhh.t"), outside("rrhh"));
    assert_eq!(
        on("clickhouse", "SELECT * FROM system.tables"),
        outside("system")
    );
    assert_eq!(
        on("clickhouse", "SELECT n.a FROM ventas.t ARRAY JOIN n"),
        Scope::Inside
    );
    assert_eq!(
        on(
            "clickhouse",
            "SELECT database, name FROM t WHERE database = 'x'"
        ),
        Scope::Inside
    );
    for code in [
        "SELECT * FROM remote('h', 'rrhh', 't')",
        "SELECT dictGet('rrhh.d', 'a', 1)",
        "SELECT * FROM merge('rrhh', '.*')",
    ] {
        assert_eq!(on("clickhouse", code), Scope::Unsure, "{code}");
    }
    assert_eq!(on("duckdb", "SELECT * FROM ventas.t"), Scope::Inside);
    assert_eq!(on("duckdb", "SELECT * FROM main.t"), Scope::Inside);
    assert_eq!(on("duckdb", "SELECT * FROM rrhh.main.t"), outside("rrhh"));
    assert_eq!(on("duckdb", "SELECT * FROM rrhh.t"), Scope::Unsure);
    assert_eq!(on("duckdb", "ATTACH 'x.db' AS y"), Scope::Unsure);
    assert_eq!(on("duckdb", "USE rrhh"), outside("rrhh"));
    let oracle = |code: &str| on_list("oracle", &["VENTAS"], code);
    assert_eq!(oracle("SELECT * FROM hr.employees"), outside("hr"));
    assert_eq!(oracle("select * from ventas.t"), Scope::Inside);
    assert_eq!(
        oracle("ALTER SESSION SET CURRENT_SCHEMA = hr"),
        outside("hr")
    );
    assert_eq!(oracle("SELECT * FROM t@remoto"), Scope::Unsure);
    assert_eq!(oracle("SELECT dbms_lob.getlength(c) FROM t"), Scope::Unsure);
    assert_eq!(on("bigquery", "SELECT * FROM `rrhh.t`"), outside("rrhh"));
    assert_eq!(on("bigquery", "SELECT * FROM ventas.t"), Scope::Inside);
    assert_eq!(
        on("bigquery", "SELECT * FROM `proyecto.ventas.t`"),
        Scope::Unsure
    );
}

#[test]
fn scope_other_languages() {
    assert_eq!(on("cassandra", "SELECT * FROM rrhh.t"), outside("rrhh"));
    assert_eq!(on("cassandra", "USE rrhh"), outside("rrhh"));
    assert_eq!(on("cassandra", "SELECT * FROM ventas.t"), Scope::Inside);
    let redis = |code: &str| on_list("redis", &["db0"], code);
    assert_eq!(redis("SELECT 3\nGET k"), outside("db3"));
    assert_eq!(redis("MOVE k 2"), outside("db2"));
    assert_eq!(redis("COPY a b DB 5"), outside("db5"));
    assert_eq!(redis("SELECT 0\nGET k"), Scope::Inside);
    assert_eq!(redis("EVAL \"return 1\" 0"), Scope::Unsure);
    assert_eq!(on("mongodb", "use rrhh\ndb.t.find({})"), outside("rrhh"));
    assert_eq!(on("mongodb", "db.t.find({ a: 1 })"), Scope::Inside);
    for code in [
        "db.getSiblingDB(\"rrhh\").t.find()",
        "db.t.aggregate([{ $out: { db: \"rrhh\", coll: \"x\" } }])",
        "db.adminCommand({ renameCollection: \"rrhh.a\", to: \"ventas.b\" })",
    ] {
        assert_eq!(on("mongodb", code), Scope::Unsure, "{code}");
    }
    assert_eq!(on("neo4j", "USE rrhh MATCH (n) RETURN n"), outside("rrhh"));
    assert_eq!(on("neo4j", "MATCH (n) RETURN n.database"), Scope::Inside);
    assert_eq!(
        on("neo4j", "CALL apoc.cypher.run('MATCH (n) RETURN n', {})"),
        Scope::Unsure
    );
    assert_eq!(
        on("influxdb", "from(bucket: \"rrhh\") |> range(start: -1h)"),
        outside("rrhh")
    );
    assert_eq!(
        on("influxdb", "from(bucket: \"ventas\") |> range(start: -1h)"),
        Scope::Inside
    );
    assert_eq!(
        on("influxdb", "from(bucket: b) |> range(start: -1h)"),
        Scope::Unsure
    );
    // DAX never leaves its model; engines DBine doesn't read for this ask.
    assert_eq!(on("powerbi", "EVALUATE 'rrhh'"), Scope::Inside);
    assert_eq!(on("couchbase", "SELECT * FROM t"), Scope::Unsure);
    assert_eq!(on("couchdb", "{\"selector\": {}}"), Scope::Unsure);
}

/// The driver crates aren't in the release app, so `redis_args` and
/// `mongo_read` mirror their parsers. These are the functions mirrored, as
/// they were when the mirrors were checked against them: when one changes,
/// make the mirror read the same way, then update its fingerprint here.
#[test]
fn scope_mirrors_match_the_drivers_parsers() {
    const REDIS: &str = include_str!("../../../crates/drivers/redis/src/command.rs");
    const MONGO: &str = include_str!("../../../crates/drivers/mongodb/src/shell.rs");
    let mirrored: &[(&str, &str, &str, u64)] = &[
        ("redis", REDIS, "fn placed(", 0xeae3_cc09_8da2_2014),
        ("redis", REDIS, "fn parse_args(", 0xc5ac_9a26_b795_41ee),
        ("mongodb", MONGO, "fn pieces(", 0x405f_0fb7_84a1_1cd8),
        ("mongodb", MONGO, "fn ws(", 0x140c_0b81_6521_0d9e),
        ("mongodb", MONGO, "fn ident(", 0x4364_3f80_9afb_4591),
        ("mongodb", MONGO, "fn helper(", 0x30e6_8a1c_a54d_e616),
        ("mongodb", MONGO, "fn key(", 0x48f2_2489_aa01_ae8e),
        ("mongodb", MONGO, "fn string(", 0x3131_796e_3155_7678),
        ("mongodb", MONGO, "fn regex(", 0xf511_2550_2186_834a),
    ];
    let mut changed = Vec::new();
    for (driver, file, signature, want) in mirrored {
        let got = fingerprint(&source_of(file, signature));
        if got != *want {
            changed.push(format!("{driver} `{signature}…`: {got:#x}"));
        }
    }
    assert!(
        changed.is_empty(),
        "the drivers' parsers changed since scope.rs mirrored them: {changed:#?}"
    );
}

/// A function's text, from its signature to its closing brace at the
/// signature's indentation, blank space collapsed.
fn source_of(file: &str, signature: &str) -> String {
    let start = file
        .find(signature)
        .unwrap_or_else(|| panic!("no `{signature}`"));
    let line = file[..start].rfind('\n').map_or(0, |n| n + 1);
    let close = format!("\n{}}}\n", &file[line..start]);
    let end = start + file[start..].find(&close).expect("its end") + close.len();
    file[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// FNV-1a: the same on every machine and Rust version.
fn fingerprint(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Lines the Redis driver reads with quotes, escapes and comments: the
/// mirror places each command where the driver's own units do (its
/// `split_script`), and takes the same words.
#[test]
fn scope_redis_reads_lines_as_the_driver() {
    let driver = dbine_drivers::find("redis").expect("the redis driver");
    let lines = [
        "GET k",
        "  SET k v  ",
        "SELECT 3 # comment",
        "\"SELECT\" 3",
        "'select' '3'",
        "SEL\"ECT\" 3",
        "\"\\x53ELECT\" 3",
        "SET k \"a \\\"b\\\" c\"",
        "SET k 'it\\'s'",
        "SET k \"\\xZZ\"",
        "SET k \"tab\\there\"   # x",
        "#SELECT 3",
        "   # only a comment",
        "",
        "SET k \"open",
        "SET k 'open",
        "\"SELECT\"3",
        "SET 'a'b",
        "SET k \"a\"\t# tab",
        "ECHO \"\\\\\"",
        "SET k \"ends with backslash\\",
    ];
    for line in lines {
        let units = driver.split_script(line);
        match redis_args(line) {
            Some((args, _)) if args.is_empty() => assert!(units.is_empty(), "{line:?}"),
            Some((_, span)) => {
                assert_eq!(units.len(), 1, "{line:?}");
                assert_eq!(
                    (units[0].start, units[0].end),
                    (span.start, span.end),
                    "{line:?}"
                );
            }
            None => {
                let t = line.trim_end();
                let start = t.len() - t.trim_start().len();
                assert_eq!(units.len(), 1, "{line:?}");
                assert_eq!((units[0].start, units[0].end), (start, t.len()), "{line:?}");
            }
        }
    }
    let words = |line: &str| {
        redis_args(line).map(|(a, _)| {
            a.iter()
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        words("\"\\x53ELECT\" 3"),
        Some(vec!["SELECT".into(), "3".into()])
    );
    assert_eq!(
        words("SEL\"ECT\" 3"),
        Some(vec!["SELECT".into(), "3".into()])
    );
    assert_eq!(
        words("SET k 'it\\'s'"),
        Some(vec!["SET".into(), "k".into(), "it's".into()])
    );
    assert_eq!(
        words("GET k # SELECT 3"),
        Some(vec!["GET".into(), "k".into()])
    );
    assert_eq!(words("SET k \"open"), None);
    assert_eq!(words("\"SELECT\"3"), None);
}

/// MongoDB scripts the shell parser accepts: `mongo_read` finds the `use`
/// units the driver's own parser finds (its editor units, `split_script`,
/// the ones `execute` runs).
#[test]
fn scope_mongo_reads_use_as_the_driver() {
    let driver = dbine_drivers::find("mongodb").expect("the mongodb driver");
    let scripts = [
        "use rrhh",
        "use rrhh;\ndb.t.find({})",
        "db.t.find({}); use rrhh\ndb.e.find({})",
        "db.t.find({}) use rrhh",
        "/**/use rrhh",
        "// c\nuse 'rrhh'",
        "/* use x */ use \"rrhh\" ;",
        "db.t.find().pretty use rrhh",
        "db.t.find({}).sort({ a: 1 }).limit(2) ; use rrhh ; ",
        "db.t.find({ show : \"\n\" }) ; use rrhh",
        "db.t.find({ a: 'x;\\'use b' }); use rrhh",
        "db.t.find({ a: /use [/] x/i }) use rrhh",
        "db.t.find({ use: 1, show: 2 })",
        "db.use.find({ a: \"use x\" })",
        "{ find: \"t\", filter: { use: \"x\" } }\nuse rrhh",
        "show collections\nuse rrhh\nshow dbs",
        "use ventas\ndb.t.insertOne({ a: 1 })\nuse rrhh\ndb.t.find({})",
        "db.t.find(\n  { a: 1 }\n)\n.limit(1)\nuse rrhh",
        "db.getCollection('use x').find({})\nuse rrhh",
    ];
    for code in scripts {
        let want: Vec<String> = driver
            .split_script(code)
            .iter()
            .filter_map(|u| {
                let rest = u.text.strip_prefix("use")?;
                rest.starts_with(char::is_whitespace).then(|| {
                    rest.trim()
                        .trim_end_matches(';')
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'')
                        .to_string()
                })
            })
            .collect();
        assert_eq!(mongo_read(code).map(|r| r.uses), Some(want), "{code:?}");
    }
}
