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
