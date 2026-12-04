use super::*;
use sqlparser::parser::ParserError;

fn pg() -> Profile {
    Profile::Sql(ScriptDialect::postgres(), Flavor::Postgres)
}
fn ms() -> Profile {
    Profile::Sql(ScriptDialect::tsql(), Flavor::Tsql)
}
fn my() -> Profile {
    Profile::Sql(ScriptDialect::mysql(), Flavor::Mysql)
}
fn ora() -> Profile {
    Profile::Sql(ScriptDialect::oracle(), Flavor::Oracle)
}
fn ansi() -> Profile {
    Profile::Sql(ScriptDialect::generic(), Flavor::Generic)
}
fn influx() -> Profile {
    Profile::Sql(ScriptDialect::generic(), Flavor::Influxql)
}
fn cql() -> Profile {
    Profile::Cql(ScriptDialect {
        dollar_quotes: true,
        backtick_idents: false,
        compound_blocks: false,
        ..ScriptDialect::generic()
    })
}

/// The rules `script` breaks.
fn rules(p: Profile, script: &str) -> Vec<&'static str> {
    lint(script, p).into_iter().map(|f| f.rule).collect()
}

/// `script` breaks `rule`, at the text `at` (its first occurrence).
#[track_caller]
fn hit(p: Profile, script: &str, rule: &str, at: &str) {
    let found = lint(script, p);
    let f = found
        .iter()
        .find(|f| f.rule == rule)
        .unwrap_or_else(|| panic!("{rule} not found in {script:?}: {found:?}"));
    assert_eq!(&script[f.start..f.end], at, "{rule} in {script:?}");
}

#[track_caller]
fn miss(p: Profile, script: &str, rule: &str) {
    let found = rules(p, script);
    assert!(
        !found.contains(&rule),
        "{rule} found in {script:?}: {found:?}"
    );
}

#[test]
fn every_rule_has_a_unique_id() {
    let mut ids: Vec<_> = RULES.iter().map(|r| r.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), RULES.len());
}

/// The UI has the texts of every rule and group (Spanish, the source:
/// `scripts/i18n/check.py` holds the other languages to it).
#[test]
fn every_rule_and_group_has_its_texts() {
    let lint: serde_json::Value =
        serde_json::from_str(include_str!("../../../web/src/locales/es/lint.json")).unwrap();
    for r in RULES {
        for key in ["title", "message", "why"] {
            assert!(lint["rules"][r.id][key].is_string(), "{} {key}", r.id);
        }
        for g in r.groups {
            let id = serde_json::to_value(g).unwrap();
            let id = id.as_str().unwrap();
            assert!(lint["groups"][id].is_string(), "group {id}");
        }
    }
}

#[test]
fn select_star() {
    hit(ansi(), "select * from t", "select-star", "*");
    hit(ms(), "SELECT TOP (10) * FROM t", "select-star", "*");
    hit(pg(), "select distinct * from t", "select-star", "*");
    miss(ansi(), "select count(*) from t", "select-star");
    miss(
        ansi(),
        "select a from t where exists (select * from u)",
        "select-star",
    );
    miss(
        ansi(),
        "select a, b from t -- select * from t",
        "select-star",
    );
    miss(ansi(), "select 'select * from t' from t", "select-star");
    miss(pg(), "select $$ select * from t $$", "select-star");
}

#[test]
fn dml_without_where() {
    hit(ansi(), "update t set a = 1", "dml-without-where", "update");
    hit(
        ansi(),
        "select 1;\ndelete from t",
        "dml-without-where",
        "delete",
    );
    miss(ansi(), "delete from t where id = 1", "dml-without-where");
    miss(ansi(), "select 'delete from t'", "dml-without-where");
}

#[test]
fn not_in_subquery() {
    hit(
        ansi(),
        "select a from t where b not in (select c from u)",
        "not-in-subquery",
        "not in",
    );
    miss(
        ansi(),
        "select a from t where b not in (1, 2)",
        "not-in-subquery",
    );
    miss(
        ansi(),
        "select a from t where not exists (select 1 from u)",
        "not-in-subquery",
    );
}

#[test]
fn leading_wildcard() {
    hit(
        ansi(),
        "select a from t where b like '%x'",
        "leading-wildcard",
        "'%x'",
    );
    hit(
        ms(),
        "select a from t where b like N'%x'",
        "leading-wildcard",
        "'%x'",
    );
    hit(
        ms(),
        "select a from t where b like '%' + @x",
        "leading-wildcard",
        "'%'",
    );
    hit(
        my(),
        "select a from t where b like concat('%', ?)",
        "leading-wildcard",
        "'%'",
    );
    hit(
        pg(),
        "select a from t where b ilike '%x%'",
        "leading-wildcard",
        "'%x%'",
    );
    miss(
        ansi(),
        "select a from t where b like 'x%'",
        "leading-wildcard",
    );
    miss(ansi(), "select 'like ''%x''' from t", "leading-wildcard");
}

#[test]
fn function_on_column() {
    hit(
        ms(),
        "select a from t where YEAR(created) = 2024",
        "function-on-column",
        "YEAR(created)",
    );
    hit(
        ansi(),
        "select a from t where x = 1 and upper(t.name) = 'A'",
        "function-on-column",
        "upper(t.name)",
    );
    hit(
        ms(),
        "select a from t where datepart(year, created) = 2024",
        "function-on-column",
        "datepart(year, created)",
    );
    miss(
        ansi(),
        "select upper(a) from t where a = 'x'",
        "function-on-column",
    );
    miss(
        ms(),
        "select a from t where a = upper(@x)",
        "function-on-column",
    );
    miss(
        ms(),
        "select a from t where upper(@x) = a",
        "function-on-column",
    );
    miss(
        ansi(),
        "select a from t where a = 1 order by upper(b) = 1",
        "function-on-column",
    );
}

#[test]
fn equals_null() {
    hit(
        ansi(),
        "select a from t where b = null",
        "equals-null",
        "= null",
    );
    hit(
        ansi(),
        "select a from t where b <> NULL",
        "equals-null",
        "<> NULL",
    );
    hit(
        my(),
        "select a from t where x = 1 and b != null",
        "equals-null",
        "!= null",
    );
    hit(
        ansi(),
        "select case when a = null then 1 end from t",
        "equals-null",
        "= null",
    );
    miss(
        ansi(),
        "update t set a = null where b is null",
        "equals-null",
    );
    miss(
        ms(),
        "create procedure p @x int = null as select 1",
        "equals-null",
    );
    miss(ms(), "declare @x int = null", "equals-null");
    miss(ora(), "begin x := null; end;", "equals-null");
    miss(ansi(), "select a from t where b = 'null'", "equals-null");
}

#[test]
fn order_by_ordinal_and_random() {
    hit(
        ansi(),
        "select a, b from t order by 2 desc",
        "order-by-ordinal",
        "2",
    );
    miss(ansi(), "select a, b from t order by b", "order-by-ordinal");
    miss(
        ansi(),
        "select a from t order by a limit 1",
        "order-by-ordinal",
    );
    hit(
        my(),
        "select a from t order by rand() limit 1",
        "order-by-random",
        "order by rand()",
    );
    hit(
        pg(),
        "select a from t order by random()",
        "order-by-random",
        "order by random()",
    );
    hit(
        ms(),
        "select top 1 a from t order by newid()",
        "order-by-random",
        "order by newid()",
    );
    miss(my(), "select rand() from t order by a", "order-by-random");
}

#[test]
fn implicit_cross_join() {
    hit(ansi(), "select * from a, b", "implicit-cross-join", ", b");
    hit(
        ansi(),
        "select * from a x, b y where x.id = 1",
        "implicit-cross-join",
        ", b y",
    );
    miss(
        ansi(),
        "select * from a x, b y where x.id = y.a_id",
        "implicit-cross-join",
    );
    miss(
        ansi(),
        "select * from a join b on a.id = b.a_id",
        "implicit-cross-join",
    );
    miss(
        pg(),
        "select * from t, unnest(t.arr) u",
        "implicit-cross-join",
    );
    miss(
        pg(),
        "select * from t, jsonb_array_elements(t.j) e",
        "implicit-cross-join",
    );
    miss(
        ansi(),
        "select a from t where b in (1, 2)",
        "implicit-cross-join",
    );
}

#[test]
fn insert_without_columns() {
    hit(
        ansi(),
        "insert into t values (1, 2)",
        "insert-without-columns",
        "insert into t",
    );
    hit(
        ms(),
        "INSERT dbo.t SELECT * FROM u",
        "insert-without-columns",
        "INSERT dbo.t",
    );
    hit(
        ms(),
        "insert into #tmp exec p",
        "insert-without-columns",
        "insert into #tmp",
    );
    miss(
        ansi(),
        "insert into t (a, b) values (1, 2)",
        "insert-without-columns",
    );
    miss(
        ms(),
        "insert into t default values",
        "insert-without-columns",
    );
    miss(my(), "insert into t set a = 1", "insert-without-columns");
    miss(
        ora(),
        "insert all into t values (1) select 1 from dual",
        "insert-without-columns",
    );
    miss(
        my(),
        "select insert('abc', 1, 1, 'x')",
        "insert-without-columns",
    );
}

#[test]
fn distinct_with_group_by() {
    hit(
        ansi(),
        "select distinct a from t group by a",
        "distinct-group-by",
        "distinct",
    );
    miss(ansi(), "select distinct a from t", "distinct-group-by");
    miss(
        ansi(),
        "select a, count(distinct b) from t group by a",
        "distinct-group-by",
    );
}

#[test]
fn union_without_all() {
    hit(
        ansi(),
        "select a from t union select a from u",
        "union-distinct",
        "union",
    );
    miss(
        ansi(),
        "select a from t union all select a from u",
        "union-distinct",
    );
    miss(
        ansi(),
        "select a from t union distinct select a from u",
        "union-distinct",
    );
}

#[test]
fn tsql_rules() {
    hit(ms(), "select a from t with (nolock)", "nolock", "nolock");
    hit(ms(), "select a from t (NOLOCK)", "nolock", "NOLOCK");
    hit(
        ms(),
        "set transaction isolation level read uncommitted",
        "nolock",
        "read uncommitted",
    );
    miss(ms(), "select nolock from t", "nolock");
    miss(ms(), "select a from t -- with (nolock)", "nolock");

    hit(
        ms(),
        "declare c cursor for select a from t",
        "cursor",
        "cursor",
    );
    hit(
        ms(),
        "declare c cursor local fast_forward for select a from t",
        "cursor",
        "cursor",
    );
    miss(ms(), "select cursor from t", "cursor");

    hit(ms(), "set rowcount 10", "set-rowcount", "set rowcount");
    miss(ms(), "set rowcount 0", "set-rowcount");
    miss(ms(), "select @@rowcount", "set-rowcount");

    hit(
        ms(),
        "insert into t (a) values (1); select @@IDENTITY",
        "global-identity",
        "@@IDENTITY",
    );
    miss(ms(), "select scope_identity()", "global-identity");
    miss(ms(), "select '@@identity'", "global-identity");

    hit(
        ms(),
        "create procedure dbo.sp_load as set nocount on; select 1",
        "sp-prefix",
        "sp_load",
    );
    miss(
        ms(),
        "create procedure dbo.usp_load as set nocount on; select 1",
        "sp-prefix",
    );
    miss(ms(), "exec sp_who", "sp-prefix");

    hit(
        ms(),
        "create or alter procedure dbo.p as\nbegin\n  select 1;\nend",
        "set-nocount",
        "create or alter procedure dbo.p",
    );
    miss(
        ms(),
        "create procedure p as\nbegin\n  set nocount on;\n  select 1;\nend",
        "set-nocount",
    );
    miss(ms(), "create view v as select 1 a", "set-nocount");
}

#[test]
fn for_update_without_nowait() {
    hit(
        pg(),
        "select a from t where id = 1 for update",
        "for-update-wait",
        "for update",
    );
    hit(
        my(),
        "select a from t where id = 1 for share",
        "for-update-wait",
        "for share",
    );
    hit(
        pg(),
        "select a from t for no key update",
        "for-update-wait",
        "for no key update",
    );
    miss(
        pg(),
        "select a from t for update skip locked",
        "for-update-wait",
    );
    miss(pg(), "select a from t for update nowait", "for-update-wait");
    miss(
        ora(),
        "select a from t for update wait 5",
        "for-update-wait",
    );
    miss(
        pg(),
        "create policy p on t for update using (true)",
        "for-update-wait",
    );
    miss(
        pg(),
        "create trigger x before update on t for each row execute function f()",
        "for-update-wait",
    );
}

#[test]
fn serial_vs_identity() {
    hit(
        pg(),
        "create table t (id serial primary key, n text)",
        "serial-identity",
        "serial",
    );
    hit(
        pg(),
        "alter table t add column big bigserial",
        "serial-identity",
        "bigserial",
    );
    miss(
        pg(),
        "create table t (id int generated always as identity)",
        "serial-identity",
    );
    miss(pg(), "select serial from t", "serial-identity");
    miss(pg(), "create table t (\"serial\" int)", "serial-identity");
}

#[test]
fn mysql_group_by() {
    hit(
        my(),
        "select a, b, count(*) from t group by a",
        "group-by-nonaggregated",
        "b",
    );
    hit(
        my(),
        "select t.a, t.b from t group by t.a",
        "group-by-nonaggregated",
        "t.b",
    );
    miss(
        my(),
        "select a, b, count(*) from t group by a, b",
        "group-by-nonaggregated",
    );
    miss(
        my(),
        "select a, b, count(*) from t group by 1, 2",
        "group-by-nonaggregated",
    );
    miss(
        my(),
        "select t.a as x, count(*) from t group by x",
        "group-by-nonaggregated",
    );
    miss(
        my(),
        "select a, max(b) from t group by a",
        "group-by-nonaggregated",
    );
    miss(my(), "select a, b from t", "group-by-nonaggregated");
}

#[test]
fn oracle_rules() {
    hit(
        ora(),
        "select a from t where rownum <= 10 order by a",
        "rownum-order-by",
        "rownum",
    );
    miss(
        ora(),
        "select * from (select a from t order by a) where rownum <= 10",
        "rownum-order-by",
    );
    hit(
        ora(),
        "select a.x from a, b where a.id = b.id(+)",
        "outer-join-plus",
        "(+)",
    );
    miss(
        ora(),
        "select a.x from a left join b on a.id = b.id",
        "outer-join-plus",
    );
    miss(ora(), "select '(+)' from dual", "outer-join-plus");
}

#[test]
fn influx_rules() {
    hit(
        influx(),
        "DELETE FROM cpu WHERE host = 'a'",
        "delete-without-time",
        "DELETE FROM cpu WHERE",
    );
    miss(
        influx(),
        "DELETE FROM cpu WHERE time < '2024-01-01'",
        "delete-without-time",
    );
    hit(
        influx(),
        "DROP SERIES FROM cpu WHERE host = 'a'",
        "drop-series",
        "DROP SERIES",
    );
    hit(
        influx(),
        "drop measurement cpu",
        "drop-series",
        "drop measurement",
    );
    miss(
        influx(),
        "SELECT * FROM cpu WHERE time > now() - 1h",
        "drop-series",
    );
}

#[test]
fn cql_rules() {
    hit(
        cql(),
        "SELECT * FROM ks.users WHERE age > 30 ALLOW FILTERING",
        "allow-filtering",
        "ALLOW FILTERING",
    );
    miss(
        cql(),
        "SELECT * FROM ks.users WHERE id = 1",
        "allow-filtering",
    );
    hit(
        cql(),
        "SELECT name FROM ks.users",
        "no-partition-key",
        "SELECT name FROM ks",
    );
    miss(
        cql(),
        "SELECT name FROM ks.users WHERE id = 1",
        "no-partition-key",
    );
    miss(cql(), "SELECT * FROM system.local", "no-partition-key");
    hit(
        cql(),
        "BEGIN BATCH\n  INSERT INTO a (id, v) VALUES (1, 'x');\n  INSERT INTO b (id, v) VALUES (1, 'x');\nAPPLY BATCH;",
        "batch-partitions",
        "BEGIN BATCH",
    );
    hit(
        cql(),
        "BEGIN UNLOGGED BATCH\n  UPDATE a SET v = 1 WHERE id = 1;\n  UPDATE a SET v = 2 WHERE id = 2;\nAPPLY BATCH;",
        "batch-partitions",
        "BEGIN UNLOGGED BATCH",
    );
    miss(
        cql(),
        "BEGIN BATCH\n  INSERT INTO a (id, c, v) VALUES (1, 1, 'x');\n  UPDATE a SET v = 'y' WHERE id = 1 AND c = 2;\nAPPLY BATCH;",
        "batch-partitions",
    );
    hit(cql(), "SELECT * FROM t WHERE id = 1", "select-star", "*");
}

#[test]
fn mongodb_rules() {
    let m = Profile::Mongodb;
    hit(m, "db.users.deleteMany({})", "write-all", "deleteMany({})");
    hit(
        m,
        "db.users.updateMany({ }, { $set: { a: 1 } })",
        "write-all",
        "updateMany({ }, { $set: { a: 1 } })",
    );
    miss(m, "db.users.deleteMany({ a: 1 })", "write-all");
    miss(
        m,
        "db.users.updateMany({ a: 1 }, { $set: { b: 2 } })",
        "write-all",
    );
    miss(
        m,
        "// db.users.deleteMany({})\ndb.users.find({ a: 1 })",
        "write-all",
    );
    miss(
        m,
        "db.users.insertOne({ note: 'deleteMany({})' })",
        "write-all",
    );

    hit(
        m,
        "db.users.find({ $where: 'this.a > 1' })",
        "where-operator",
        "$where",
    );
    hit(
        m,
        "db.users.find({ \"$where\": \"this.a > 1\" })",
        "where-operator",
        "\"$where\"",
    );
    miss(m, "db.users.find({ note: '$where' })", "where-operator");

    hit(
        m,
        "db.users.find({ name: /abc/i })",
        "unanchored-regex",
        "/abc/i",
    );
    hit(
        m,
        "db.users.find({ name: { $regex: 'abc' } })",
        "unanchored-regex",
        "'abc'",
    );
    miss(m, "db.users.find({ name: /^abc/ })", "unanchored-regex");
    miss(
        m,
        "db.users.find({ name: { $regex: \"^abc\" } })",
        "unanchored-regex",
    );
    miss(m, "db.users.find({ n: 'a/b/c' })", "unanchored-regex");

    hit(m, "db.users.find()", "read-all", "find()");
    hit(m, "db.users.find({}).limit(5)", "read-all", "find({})");
    miss(m, "db.users.find({ a: 1 })", "read-all");
}

#[test]
fn couchdb_rules() {
    let c = Profile::Couchdb;
    hit(
        c,
        "{\"selector\": {}, \"limit\": 10}",
        "read-all",
        "\"selector\": {}",
    );
    miss(c, "{\"selector\": {\"a\": 1}}", "read-all");
    hit(
        c,
        "{\"selector\": {\"name\": {\"$regex\": \"abc\"}}}",
        "unanchored-regex",
        "\"abc\"",
    );
    miss(
        c,
        "{\"selector\": {\"name\": {\"$regex\": \"^abc\"}}}",
        "unanchored-regex",
    );
    miss(c, "# {\"selector\": {}}\nGET /db/_all_docs", "read-all");
}

#[test]
fn search_rules() {
    let s = Profile::Search;
    hit(
        s,
        "POST /logs/_delete_by_query\n{ \"query\": { \"match_all\": {} } }",
        "write-all",
        "POST /logs/_delete_by_query",
    );
    hit(
        s,
        "POST /logs/_delete_by_query\n{}",
        "write-all",
        "POST /logs/_delete_by_query",
    );
    miss(
        s,
        "POST /logs/_delete_by_query\n{ \"query\": { \"term\": { \"a\": 1 } } }",
        "write-all",
    );
    miss(
        s,
        "GET /logs/_search\n{ \"query\": { \"match_all\": {} } }",
        "write-all",
    );
    hit(
        s,
        "POST /solr/core/update\n{ \"delete\": { \"query\": \"*:*\" } }",
        "write-all",
        "POST /solr/core/update",
    );
    miss(
        s,
        "POST /solr/core/update\n{ \"delete\": { \"query\": \"id:1\" } }",
        "write-all",
    );

    hit(
        s,
        "GET /i/_search\n{ \"query\": { \"wildcard\": { \"name\": \"*abc\" } } }",
        "leading-wildcard",
        "\"*abc\"",
    );
    hit(
        s,
        "GET /i/_search\n{ \"query\": { \"wildcard\": { \"name\": { \"value\": \"?bc\" } } } }",
        "leading-wildcard",
        "\"?bc\"",
    );
    hit(
        s,
        "GET /i/_search\n{ \"query\": { \"query_string\": { \"query\": \"name:*abc\" } } }",
        "leading-wildcard",
        "\"name:*abc\"",
    );
    hit(
        s,
        "GET /solr/core/select?q=name:*abc",
        "leading-wildcard",
        "GET /solr/core/select?q=name:*abc",
    );
    miss(s, "GET /solr/core/select?q=*:*", "leading-wildcard");
    miss(
        s,
        "GET /i/_search\n{ \"query\": { \"wildcard\": { \"name\": \"abc*\" } } }",
        "leading-wildcard",
    );
    miss(
        s,
        "# GET /solr/core/select?q=name:*abc\nGET /i/_count",
        "leading-wildcard",
    );
}

#[test]
fn redis_rules() {
    let r = Profile::Redis;
    hit(r, "KEYS *", "keys-command", "KEYS *");
    hit(r, "get a\nkeys user:*", "keys-command", "keys user:*");
    miss(r, "SCAN 0 MATCH user:* COUNT 100", "keys-command");
    miss(r, "GET keys", "keys-command");
    miss(r, "# KEYS *\nGET a", "keys-command");
    hit(r, "FLUSHALL", "flush", "FLUSHALL");
    hit(r, "flushdb async", "flush", "flushdb async");
    miss(r, "SET flushall 1", "flush");
    hit(r, "HGETALL user:1", "big-read", "HGETALL user:1");
    hit(r, "SMEMBERS tags", "big-read", "SMEMBERS tags");
    hit(r, "LRANGE q 0 -1", "big-read", "LRANGE q 0 -1");
    miss(r, "LRANGE q 0 9", "big-read");
    miss(r, "HGET user:1 name", "big-read");
}

#[test]
fn etcd_rules() {
    let e = Profile::Etcd;
    hit(e, "del \"\" --prefix", "write-all", "del \"\" --prefix");
    hit(
        e,
        "del --from-key '\\0'",
        "write-all",
        "del --from-key '\\0'",
    );
    miss(e, "del /app/ --prefix", "write-all");
    hit(e, "get \"\" --prefix", "read-all", "get \"\" --prefix");
    miss(e, "get \"\" --prefix --limit=100", "read-all");
    miss(e, "get /app/x", "read-all");
}

#[test]
fn cypher_rules() {
    let c = Profile::Cypher;
    hit(
        c,
        "MATCH (n) WHERE n.name = 'x' RETURN n",
        "match-without-label",
        "(n)",
    );
    miss(
        c,
        "MATCH (n:Person) WHERE n.name = 'x' RETURN n",
        "match-without-label",
    );
    miss(c, "MATCH (n {name: 'x'}) RETURN n", "match-without-label");
    miss(
        c,
        "MATCH (a:Person) MATCH (a)-->(b) RETURN b",
        "match-without-label",
    );
    miss(
        c,
        "MATCH ()-[r:KNOWS]->() RETURN count(r)",
        "match-without-label",
    );
    miss(
        c,
        "// MATCH (n) RETURN n\nMATCH (n:A) RETURN n",
        "match-without-label",
    );

    hit(
        c,
        "MATCH (a:A), (b:B) RETURN a, b",
        "cartesian-product",
        "(b:B)",
    );
    miss(
        c,
        "MATCH (a:A), (b:B), (a)-->(b) RETURN a, b",
        "cartesian-product",
    );
    miss(c, "MATCH (a:A)-->(b:B) RETURN a, b", "cartesian-product");

    hit(
        c,
        "MATCH (n) DETACH DELETE n",
        "detach-delete-all",
        "DETACH DELETE",
    );
    hit(
        c,
        "MATCH (n:Temp) DETACH DELETE n",
        "detach-delete-all",
        "DETACH DELETE",
    );
    miss(
        c,
        "MATCH (n:Temp) WHERE n.at < 5 DETACH DELETE n",
        "detach-delete-all",
    );
    miss(
        c,
        "MATCH (n:Temp {id: 1}) DETACH DELETE n",
        "detach-delete-all",
    );
    miss(c, "RETURN 'MATCH (n) DETACH DELETE n'", "detach-delete-all");
}

#[test]
fn flux_has_no_rules() {
    assert!(lint("from(bucket: \"b\") |> range(start: 0)", Profile::None).is_empty());
}

/// How many times longer the big script of a growth check is.
pub(super) const GROWTH: usize = 4;

/// Lints `small` and `big`, the same script [`GROWTH`] times as long, and
/// checks that the time grows linearly: about `GROWTH` times as long, where
/// a quadratic pass (each line reading the whole script again, say) takes
/// `GROWTH²` times; the bound is halfway between the two, on a log scale.
/// A ratio, not a time: a slow or busy machine (CI runs the tests in
/// parallel, in a debug build) slows both alike, which a bound in ms
/// didn't survive. Each size counts its fastest of a few runs, interleaved,
/// so a moment of contention doesn't land on one size only; and a ratio
/// over the bound is measured again: a quadratic pass is over it every
/// time, a burst of contention seldom three times running. Returns the big
/// script's findings.
pub(super) fn grows_linearly(name: &str, p: Profile, small: &str, big: &str) -> Vec<Finding> {
    use std::time::{Duration, Instant};
    const RUNS: usize = 3;
    const ATTEMPTS: usize = 3;
    let time = |script: &str| {
        let started = Instant::now();
        let found = lint(script, p);
        (started.elapsed(), found)
    };
    // Warm up (lazy tables, the allocator) before timing.
    time(small);
    let bound = (GROWTH as f64).powf(1.5);
    let (lines_small, lines_big) = (small.lines().count(), big.lines().count());
    let mut best = f64::INFINITY;
    for _ in 0..ATTEMPTS {
        let (mut fast_small, mut fast_big) = (Duration::MAX, Duration::MAX);
        let mut found = Vec::new();
        for _ in 0..RUNS {
            fast_small = fast_small.min(time(small).0);
            let (took, f) = time(big);
            fast_big = fast_big.min(took);
            found = f;
        }
        let ratio = fast_big.as_secs_f64() / fast_small.as_secs_f64().max(1e-9);
        eprintln!(
            "lint {name}: {lines_small} lines {fast_small:?}, {lines_big} lines {fast_big:?}: x{ratio:.1}"
        );
        if ratio < bound {
            return found;
        }
        best = best.min(ratio);
    }
    panic!(
        "{name}: {lines_big} lines took at best {best:.1} times as long as {lines_small} \
         in {ATTEMPTS} attempts; linear is about {GROWTH}, the bound {bound}"
    );
}

/// Big scripts lint in time linear in their length (see
/// [`grows_linearly`]): 1,250 and 5,000 lines of each profile.
#[test]
fn big_scripts_are_fast() {
    let unit = "SELECT a.id, upper(b.name) FROM a JOIN b ON a.id = b.a_id WHERE a.x = 'ñ%' AND b.y LIKE 'z%' ORDER BY 1;\n\
                UPDATE t SET v = NULL WHERE id IN (SELECT id FROM u WHERE w = 1);\n\
                INSERT INTO t (a, b) VALUES (1, 'x');\n\
                -- a comment\n\
                DELETE FROM t WHERE id = 2;\n";
    let (small, script) = (unit.repeat(1000 / GROWTH), unit.repeat(1000));
    assert_eq!(script.lines().count(), 5000);
    for p in [pg(), ms(), my(), ora()] {
        assert!(!grows_linearly(&name(&p), p, &small, &script).is_empty());
    }
    let mongo = "db.users.find({ name: /abc/ }).limit(5)\n";
    grows_linearly(
        "Mongodb",
        Profile::Mongodb,
        &mongo.repeat(5000 / GROWTH),
        &mongo.repeat(5000),
    );
    // The vector consoles: five lines per unit, with its findings.
    let consoles = [
        (
            Profile::Qdrant,
            "POST /collections/docs/points/delete\n{\"filter\": {}}\n\nPOST /collections/docs/points/query\n{\"query\": [0.1, 0.2], \"limit\": 5, \"filter\": {\"must\": [{\"key\": \"a\", \"match\": {\"value\": 1}}]}}\n",
            1,
        ),
        (
            Profile::Chroma,
            "POST /collections/docs/get\n{\"include\": [\"documents\"]}\n\nPOST /collections/docs/query\n{\"query_embeddings\": [[0.1, 0.2]], \"n_results\": 5, \"where\": {\"genero\": \"ensayo\"}}\n",
            1,
        ),
        (
            Profile::Milvus,
            "POST /v2/vectordb/collections/drop\n{\"collectionName\": \"docs\"}\n\nPOST /v2/vectordb/entities/search\n{\"collectionName\": \"docs\", \"data\": [[0.1, 0.2]], \"annsField\": \"v\", \"limit\": 5}\n",
            1,
        ),
        (
            Profile::Pinecone,
            "POST /indexes/docs/vectors/delete\n{\"deleteAll\": true}\n\nPOST /indexes/docs/query\n{\"vector\": [0.1, 0.2], \"topK\": 5, \"filter\": {\"genre\": {\"$eq\": \"drama\"}}}\n",
            1,
        ),
        (
            Profile::Weaviate,
            "SEARCH {\"collection\": \"Article\", \"limit\": 5, \"hybridSearch\": {\"query\": \"texto\"}}\n\n{\n  Get { Article(limit: 10, where: {path: [\"n\"], operator: Equal, valueInt: 1}) { title } }\n}\n",
            1,
        ),
        (
            Profile::Ahnlich,
            "CLEARSTORE docs\nGETSIMN 5 WITH [0.1, 0.2, 0.3] USING cosinesimilarity IN docs WHERE (autor = ana)\nSET (([0.1, 0.2, 0.3], {autor: ana, tema: rust})) IN docs\nDELPRED ((autor = ana) OR (autor != luis)) IN docs\n# a comment\n",
            1,
        ),
        (
            lance(),
            "SELECT * FROM docs;\nSELECT id, _distance FROM docs ORDER BY distance(vector, [0.1, 0.2, 0.3], 'metric=cosine');\nDELETE FROM docs WHERE id = 1;\n-- a comment\nUPDATE docs SET n = n + 1 WHERE id = 1;\n",
            // select-star and read-all, distance-without-limit.
            3,
        ),
        (
            Profile::Helixdb,
            "POST /v2/query\n{\"request_type\": \"write\", \"query\": {\"write\": {\"entries\": [{\"query\": {\"name\": \"x\", \"root\": {\"drop\": {\"input\": {\"nodes\": {\"reference\": \"all\"}}}}}}], \"returns\": [\"x\"]}}}\nMATCH (n:Doc)-[:CITES]->(m:Doc) WHERE n.year > 2020 RETURN m LIMIT 5;\nSELECT title FROM Doc WHERE year > 2020;\n// a comment\n",
            1,
        ),
    ];
    for (p, unit, each) in consoles {
        let script = unit.repeat(1000);
        assert_eq!(script.lines().count(), 5000, "{p:?}");
        let found = grows_linearly(&name(&p), p, &unit.repeat(1000 / GROWTH), &script);
        assert_eq!(found.len(), 1000 * each, "{p:?}");
    }
    // One HelixDB native batch: its body is read once, not again at each
    // line.
    let entry = "{\"query\": {\"name\": \"x\", \"root\": {\"limit\": {\"input\": {\"value_map\": {\"input\": {\"nodes\": {\"reference\": \"all\"}}}}, \"count\": {\"literal\": 10}}}}},\n";
    let batch = |lines: usize| {
        format!(
            "{{\"request_type\": \"read\", \"query\": {{\"read\": {{\"entries\": [\n{}{{}}\n], \"returns\": [\"x\"]}}}}}}",
            entry.repeat(lines - 3)
        )
    };
    let big = batch(5000);
    assert_eq!(big.lines().count(), 5000);
    let found = grows_linearly(
        "a HelixDB batch",
        Profile::Helixdb,
        &batch(5000 / GROWTH),
        &big,
    );
    assert!(found.is_empty(), "{found:?}");
}

fn lance() -> Profile {
    Profile::Sql(ScriptDialect::generic(), Flavor::Lancedb)
}

/// A profile's name for the growth checks' messages: the flavor of a SQL
/// one, whose dialect would take a screen.
fn name(p: &Profile) -> String {
    match p {
        Profile::Sql(_, flavor) => format!("{flavor:?}"),
        p => format!("{p:?}"),
    }
}

/// `script` breaks `rule`, and its message shows `value` as `key`.
#[track_caller]
fn shows(p: Profile, script: &str, rule: &str, key: &str, value: &str) {
    let found = lint(script, p);
    let f = found
        .iter()
        .find(|f| f.rule == rule)
        .unwrap_or_else(|| panic!("{rule} not found in {script:?}: {found:?}"));
    assert_eq!(
        f.params
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str()),
        Some(value),
        "{rule} in {script:?}"
    );
}

/// The examples of a driver's QUERY_HELP, linted: the rules don't flag
/// the ordinary requests the help teaches.
#[track_caller]
fn clean(p: Profile, script: &str) {
    let found = lint(script, p);
    assert!(found.is_empty(), "{p:?} flagged {script:?}: {found:?}");
}

#[test]
fn qdrant_rules() {
    let q = Profile::Qdrant;
    // QUERY_HELP's requests.
    clean(
        q,
        "GET /collections\n\nGET /collections/docs\n\n\
         POST /collections/docs/points/scroll\n{\"limit\": 10, \"with_payload\": true, \"with_vector\": true}\n\n\
         POST /collections/docs/points/query\n{\"query\": [0.1, 0.2], \"using\": \"text\", \"limit\": 5, \"with_payload\": true}\n\n\
         POST /collections/docs/points/count\n{\"exact\": true}\n\n\
         PUT /collections/docs/points?wait=true\n{\"points\": [{\"id\": 1, \"vector\": [0.1, 0.2], \"payload\": {\"a\": 1}}]}",
    );
    // An empty filter matches every point (Qdrant 1.17: `{}`, `must: []`,
    // `should: []` and `must_not: []` each deleted all 30 points).
    hit(
        q,
        "POST /collections/docs/points/delete?wait=true\n{\"filter\": {}}",
        "write-all",
        "POST /collections/docs/points/delete?wait=true",
    );
    shows(
        q,
        "POST /collections/docs/points/delete?wait=true\n{\"filter\": {}}",
        "write-all",
        "call",
        "POST /collections/docs/points/delete?wait=true",
    );
    hit(
        q,
        "POST /collections/docs/points/delete\n{\"filter\": {\"must\": [], \"must_not\": []}}",
        "write-all",
        "POST /collections/docs/points/delete",
    );
    hit(
        q,
        "POST /collections/docs/points/payload/clear\n{\"filter\": {\"should\": []}}",
        "write-all",
        "POST /collections/docs/points/payload/clear",
    );
    hit(
        q,
        "PUT /collections/docs/points/payload\n{\"payload\": {\"a\": 1}, \"filter\": {}}",
        "write-all",
        "PUT /collections/docs/points/payload",
    );
    hit(
        q,
        "POST /collections/docs/points/vectors/delete\n{\"vector\": [\"text\"], \"filter\": {}}",
        "write-all",
        "POST /collections/docs/points/vectors/delete",
    );
    hit(
        q,
        "POST /collections/docs/points/batch\n{\"operations\": [{\"upsert\": {\"points\": []}}, {\"delete\": {\"filter\": {}}}]}",
        "write-all",
        "POST /collections/docs/points/batch",
    );
    miss(
        q,
        "POST /collections/docs/points/delete\n{\"points\": [1, 2]}",
        "write-all",
    );
    miss(
        q,
        "POST /collections/docs/points/delete\n{\"filter\": {\"must\": [{\"key\": \"city\", \"match\": {\"value\": \"London\"}}]}}",
        "write-all",
    );
    // Qdrant refuses a delete without points or filter (a format error).
    miss(q, "POST /collections/docs/points/delete\n{}", "write-all");
    // Reads with an empty filter read; scroll and query default to 10.
    miss(
        q,
        "POST /collections/docs/points/scroll\n{\"filter\": {}}",
        "write-all",
    );
    clean(q, "POST /collections/docs/points/scroll\n{}");
    clean(
        q,
        "POST /collections/docs/points/query\n{\"query\": [0.1, 0.2]}",
    );
    // The body is the request's own: a filter further down is another's.
    miss(
        q,
        "POST /collections/docs/points/delete\n{\"points\": [1]}\n\nPOST /collections/docs/points/scroll\n{\"filter\": {}}",
        "write-all",
    );
    miss(
        q,
        "# POST /collections/docs/points/delete\n# {\"filter\": {}}\nGET /collections",
        "write-all",
    );

    hit(
        q,
        "DELETE /collections/docs",
        "drop-collection",
        "DELETE /collections/docs",
    );
    shows(
        q,
        "DELETE /collections/docs?timeout=30",
        "drop-collection",
        "call",
        "DELETE /collections/docs?timeout=30",
    );
    // A payload index and a snapshot keep the points.
    miss(q, "DELETE /collections/docs/index/city", "drop-collection");
    miss(
        q,
        "DELETE /collections/docs/snapshots/s1.snapshot",
        "drop-collection",
    );
    miss(q, "GET /collections/docs", "drop-collection");
}

#[test]
fn chroma_rules() {
    let c = Profile::Chroma;
    clean(
        c,
        "GET /collections\n\nGET /collections/docs\n\n\
         POST /collections/docs/get\n{\"limit\": 10, \"include\": [\"documents\", \"metadatas\", \"embeddings\"]}\n\n\
         POST /collections/docs/query\n{\"query_embeddings\": [[0.1, 0.2]], \"n_results\": 5, \"where\": {\"genero\": \"ensayo\"}}\n\n\
         GET /collections/docs/count\n\n\
         POST /collections/docs/upsert\n{\"ids\": [\"a\"], \"embeddings\": [[0.1, 0.2]], \"documents\": [\"x\"], \"metadatas\": [{\"a\": 1}]}",
    );
    // get without limit, ids or where returns every record (1.x: 150 of 150).
    hit(
        c,
        "POST /collections/docs/get\n{\"include\": [\"documents\", \"embeddings\"]}",
        "read-all",
        "POST /collections/docs/get",
    );
    shows(
        c,
        "POST /collections/docs/get",
        "read-all",
        "call",
        "POST /collections/docs/get",
    );
    hit(
        c,
        "POST /api/v2/tenants/t/databases/db/collections/docs/get\n{}",
        "read-all",
        "POST /api/v2/tenants/t/databases/db/collections/docs/get",
    );
    miss(
        c,
        "POST /collections/docs/get\n{\"ids\": [\"a\", \"b\"]}",
        "read-all",
    );
    miss(
        c,
        "POST /collections/docs/get\n{\"where\": {\"genero\": \"ensayo\"}}",
        "read-all",
    );
    miss(
        c,
        "POST /collections/docs/get\n{\"where_document\": {\"$contains\": \"gato\"}}",
        "read-all",
    );
    // query's n_results defaults to 10.
    clean(
        c,
        "POST /collections/docs/query\n{\"query_embeddings\": [[0.1, 0.2]]}",
    );
    // Chroma refuses a delete without ids or where (0.5, 0.6) or deletes
    // nothing (1.x): not a write of everything.
    clean(c, "POST /collections/docs/delete\n{}");

    hit(
        c,
        "DELETE /collections/docs",
        "drop-collection",
        "DELETE /collections/docs",
    );
    hit(
        c,
        "DELETE /collections/docs?dbine_records_first=true",
        "drop-collection",
        "DELETE /collections/docs?dbine_records_first=true",
    );
    hit(
        c,
        "DELETE /api/v2/tenants/t/databases/db/collections/docs",
        "drop-collection",
        "DELETE /api/v2/tenants/t/databases/db/collections/docs",
    );
    // A database goes with its collections.
    hit(
        c,
        "DELETE /databases/db",
        "drop-collection",
        "DELETE /databases/db",
    );
    miss(
        c,
        "POST /collections/docs/delete\n{\"ids\": [\"a\"]}",
        "drop-collection",
    );
}

#[test]
fn milvus_rules() {
    let m = Profile::Milvus;
    clean(
        m,
        "POST /v2/vectordb/collections/list\n\n\
         POST /v2/vectordb/collections/describe\n{\"collectionName\": \"docs\"}\n\n\
         POST /v2/vectordb/entities/query\n{\"collectionName\": \"docs\", \"filter\": \"id > 0\", \"outputFields\": [\"*\"], \"limit\": 10}\n\n\
         POST /v2/vectordb/entities/search\n{\"collectionName\": \"docs\", \"data\": [[0.1, 0.2]], \"annsField\": \"v\", \"limit\": 5, \"outputFields\": [\"*\"]}\n\n\
         POST /v2/vectordb/entities/insert\n{\"collectionName\": \"docs\", \"data\": [{\"id\": 1, \"v\": [0.1, 0.2]}]}\n\n\
         POST /v2/vectordb/collections/load\n{\"collectionName\": \"docs\"}",
    );
    hit(
        m,
        "POST /v2/vectordb/collections/drop\n{\"collectionName\": \"docs\"}",
        "drop-collection",
        "POST /v2/vectordb/collections/drop",
    );
    hit(
        m,
        "POST /v2/vectordb/partitions/drop\n{\"collectionName\": \"docs\", \"partitionName\": \"p1\"}",
        "drop-collection",
        "POST /v2/vectordb/partitions/drop",
    );
    // An index goes without the data; a database must be empty first.
    miss(
        m,
        "POST /v2/vectordb/indexes/drop\n{\"collectionName\": \"docs\", \"indexName\": \"v\"}",
        "drop-collection",
    );
    miss(
        m,
        "POST /v2/vectordb/databases/drop\n{\"dbName\": \"d\"}",
        "drop-collection",
    );
    miss(
        m,
        "POST /v2/vectordb/collections/release\n{\"collectionName\": \"docs\"}",
        "drop-collection",
    );
    // Milvus 2.6 refuses an empty, missing or always-true delete filter,
    // and query and search default to 100 entities.
    clean(
        m,
        "POST /v2/vectordb/entities/delete\n{\"collectionName\": \"docs\", \"filter\": \"\"}",
    );
    clean(
        m,
        "POST /v2/vectordb/entities/query\n{\"collectionName\": \"docs\", \"filter\": \"id > 0\"}",
    );
}

#[test]
fn pinecone_rules() {
    let p = Profile::Pinecone;
    clean(
        p,
        "GET /indexes\n\nGET /indexes/docs\n\n\
         POST /indexes/docs/query\n{\"vector\": [0.1, 0.2], \"topK\": 5, \"includeMetadata\": true, \"filter\": {\"genre\": {\"$eq\": \"drama\"}}}\n\n\
         GET /indexes/docs/vectors/fetch?ids=a&ids=b\n\n\
         GET /indexes/docs/vectors/list?limit=100&fetch=true\n\n\
         POST /indexes/docs/vectors/upsert\n{\"vectors\": [{\"id\": \"a\", \"values\": [0.1, 0.2], \"metadata\": {\"a\": 1}}]}\n\n\
         POST /indexes/docs/describe_index_stats\n\n\
         POST /indexes/docs/documents/search\n{\"score_by\": [{\"type\": \"dense_vector\", \"field\": \"embedding\", \"values\": [0.1, 0.2]}], \"top_k\": 5, \"include_fields\": [\"*\"]}",
    );
    // deleteAll empties the namespace (Pinecone Local: 20 records to 0).
    hit(
        p,
        "POST /indexes/docs/vectors/delete\n{\"deleteAll\": true, \"namespace\": \"en\"}",
        "write-all",
        "POST /indexes/docs/vectors/delete",
    );
    hit(
        p,
        "POST /indexes/docs/vectors/delete\n{\"filter\": {}}",
        "write-all",
        "POST /indexes/docs/vectors/delete",
    );
    hit(
        p,
        "POST /indexes/docs/namespaces/en/documents/delete\n{\"delete_all\": true}",
        "write-all",
        "POST /indexes/docs/namespaces/en/documents/delete",
    );
    hit(
        p,
        "POST /indexes/docs/vectors/update\n{\"filter\": {}, \"setMetadata\": {\"a\": 1}}",
        "write-all",
        "POST /indexes/docs/vectors/update",
    );
    miss(
        p,
        "POST /indexes/docs/vectors/delete\n{\"ids\": [\"a\", \"b\"]}",
        "write-all",
    );
    miss(
        p,
        "POST /indexes/docs/vectors/delete\n{\"filter\": {\"genre\": {\"$eq\": \"drama\"}}}",
        "write-all",
    );
    miss(
        p,
        "POST /indexes/docs/vectors/delete\n{\"deleteAll\": false, \"ids\": [\"a\"]}",
        "write-all",
    );
    // Without ids, filter or deleteAll a delete deletes nothing.
    clean(
        p,
        "POST /indexes/docs/vectors/delete\n{\"namespace\": \"en\"}",
    );
    // A query's empty filter only reads.
    miss(
        p,
        "POST /indexes/docs/query\n{\"vector\": [0.1, 0.2], \"topK\": 5, \"filter\": {}}",
        "write-all",
    );

    hit(
        p,
        "DELETE /indexes/docs",
        "drop-collection",
        "DELETE /indexes/docs",
    );
    hit(
        p,
        "DELETE /indexes/docs/namespaces/en",
        "drop-collection",
        "DELETE /indexes/docs/namespaces/en",
    );
    miss(
        p,
        "DELETE /indexes/docs/namespace-aliases/latest",
        "drop-collection",
    );
    miss(p, "GET /indexes/docs/namespaces/en", "drop-collection");
}

#[test]
fn weaviate_rules() {
    let w = Profile::Weaviate;
    // QUERY_HELP's examples: only the hybrid search calls a model.
    let help = "SEARCH {\"collection\": \"Article\", \"limit\": 10, \"metadata\": {\"vector\": true}}\n\n\
                SEARCH {\"collection\": \"Article\", \"limit\": 5, \"nearVector\": {\"vector\": [0.1, 0.2]}, \"metadata\": {\"distance\": true}}\n\n\
                SEARCH {\"collection\": \"Article\", \"filters\": {\"operator\": \"OPERATOR_EQUAL\", \"target\": {\"property\": \"title\"}, \"valueText\": \"x\"}, \"sortBy\": [{\"path\": [\"title\"], \"ascending\": true}], \"limit\": 10}\n\n\
                SEARCH {\"collection\": \"Article\", \"limit\": 5, \"hybridSearch\": {\"query\": \"texto\", \"alphaParam\": 0.5, \"useAlphaParam\": true}}\n\n\
                AGGREGATE {\"collection\": \"Article\", \"objectsCount\": true}\n\n\
                POST /v1/search/Article/near-vector\n{\"vector\": [0.1, 0.2], \"limit\": 5}\n\n\
                { Get { Article(limit: 10) { title _additional { id vector } } } }\n\n\
                GET /v1/schema\n\n\
                GET /v1/objects?class=Article&limit=10&include=vector\n\n\
                POST /v1/objects\n{\"class\": \"Article\", \"properties\": {\"title\": \"Hola\"}, \"vector\": [0.1, 0.2]}";
    assert_eq!(rules(w, help), ["model-call"]);
    hit(w, help, "model-call", "\"hybridSearch\"");
    shows(w, help, "model-call", "call", "hybridSearch");

    // GraphQL.
    hit(
        w,
        "{ Get { Article(nearText: {concepts: [\"gato\"]}, limit: 5) { title } } }",
        "model-call",
        "nearText",
    );
    hit(
        w,
        "{\n  Get {\n    Article(hybrid: {query: \"gato\", alpha: 0.5}) { title }\n  }\n}",
        "model-call",
        "hybrid",
    );
    hit(
        w,
        "{ Get { Article(limit: 3) { title _additional { generate(singleResult: {prompt: \"Resumí {title}\"}) { singleResult } } } } }",
        "model-call",
        "generate",
    );
    hit(
        w,
        "{ Get { Article(bm25: {query: \"gato\"}) { title _additional { rerank(property: \"title\", query: \"gato\") { score } } } } }",
        "model-call",
        "rerank",
    );
    hit(
        w,
        "{ Get { Article(ask: {question: \"¿Quién?\"}) { title } } }",
        "model-call",
        "ask",
    );
    hit(
        w,
        "{ Get { Photo(nearImage: {image: \"iVBORw0\"}) { name } } }",
        "model-call",
        "nearImage",
    );
    // A hybrid search with its vector doesn't vectorize the query.
    miss(
        w,
        "{ Get { Article(hybrid: {query: \"gato\", vector: [0.1, 0.2]}) { title } } }",
        "model-call",
    );
    // gRPC's SearchRequest.
    hit(
        w,
        "SEARCH {\"collection\": \"Article\", \"nearText\": {\"query\": [\"gato\"]}, \"limit\": 5}",
        "model-call",
        "\"nearText\"",
    );
    hit(
        w,
        "SEARCH\n{\"collection\": \"Article\", \"limit\": 3, \"generative\": {\"single\": {\"prompt\": \"Resumí\"}}}",
        "model-call",
        "\"generative\"",
    );
    hit(
        w,
        "SEARCH {\"collection\": \"Article\", \"bm25Search\": {\"query\": \"gato\"}, \"rerank\": {\"property\": \"title\"}}",
        "model-call",
        "\"rerank\"",
    );
    hit(
        w,
        "SEARCH {\"collection\": \"Article\", \"near_text\": {\"query\": [\"gato\"]}}",
        "model-call",
        "\"near_text\"",
    );
    miss(
        w,
        "SEARCH {\"collection\": \"Article\", \"hybridSearch\": {\"query\": \"gato\", \"vectors\": [{\"vectorBytes\": \"AAAA\"}]}}",
        "model-call",
    );
    // REST's search API.
    hit(
        w,
        "POST /v1/search/Article/near-text\n{\"query\": \"gato\", \"limit\": 5}",
        "model-call",
        "POST /v1/search/Article/near-text",
    );
    hit(
        w,
        "POST /v1/search/Article/hybrid\n{\"query\": \"gato\"}",
        "model-call",
        "POST /v1/search/Article/hybrid",
    );
    clean(w, "POST /v1/search/Article/bm25\n{\"query\": \"gato\"}");
    // Not a model call: a property named like one, strings, comments.
    clean(
        w,
        "POST /v1/objects\n{\"class\": \"Article\", \"properties\": {\"rerank\": 1, \"generative\": \"x\"}}",
    );
    clean(
        w,
        "{ Get { Article(bm25: {query: \"nearText: gato\"}) { title generate } } }",
    );
    clean(
        w,
        "# SEARCH {\"collection\": \"Article\", \"nearText\": {\"query\": [\"gato\"]}}\nGET /v1/schema",
    );

    // Batch delete: Weaviate refuses one without where ("empty
    // match.where clause"); Like "*" on the id matches every object.
    hit(
        w,
        "DELETE /v1/batch/objects\n{\"match\": {\"class\": \"Article\", \"where\": {\"path\": [\"id\"], \"operator\": \"Like\", \"valueText\": \"*\"}}}",
        "write-all",
        "DELETE /v1/batch/objects",
    );
    miss(
        w,
        "DELETE /v1/batch/objects\n{\"match\": {\"class\": \"Article\", \"where\": {\"path\": [\"title\"], \"operator\": \"Like\", \"valueText\": \"gat*\"}}}",
        "write-all",
    );
    miss(
        w,
        "DELETE /v1/batch/objects\n{\"match\": {\"class\": \"Article\", \"where\": {\"operator\": \"And\", \"operands\": [{\"path\": [\"id\"], \"operator\": \"Like\", \"valueText\": \"*\"}, {\"path\": [\"n\"], \"operator\": \"Equal\", \"valueInt\": 1}]}}}",
        "write-all",
    );
    clean(
        w,
        "DELETE /v1/batch/objects\n{\"match\": {\"class\": \"Article\"}}",
    );

    hit(
        w,
        "DELETE /v1/schema/Article",
        "drop-collection",
        "DELETE /v1/schema/Article",
    );
    hit(
        w,
        "DELETE /v1/schema/Article/tenants\n[\"acme\"]",
        "drop-collection",
        "DELETE /v1/schema/Article/tenants",
    );
    miss(
        w,
        "DELETE /v1/objects/Article/36ddd591-2dee-4e7e-a3cc-eb86d30a4303",
        "drop-collection",
    );
    miss(w, "GET /v1/schema/Article", "drop-collection");
}

#[test]
fn ahnlich_rules() {
    let a = Profile::Ahnlich;
    // QUERY_HELP's commands (Redis's rules would read SET and GETKEY).
    clean(
        a,
        "LISTSTORES\n\
         GETSTORE docs\n\
         CREATESTORE docs DIMENSION 3 PREDICATES (autor) NONLINEARALGORITHMINDEX (kdtree)\n\
         SET (([0.1, 0.2, 0.3], {autor: ana, tema: rust})) IN docs\n\
         GETSIMN 5 WITH [0.1, 0.2, 0.3] USING cosinesimilarity IN docs WHERE (autor = ana)\n\
         GETKEY ([0.1, 0.2, 0.3]) IN docs; GETPRED (autor IN (ana, luis)) IN docs\n\
         LISTSTOREENTRIES docs LIMIT 100; DELKEY ([0.1, 0.2, 0.3]) IN docs",
    );
    // LIMIT defaults to 100.
    clean(a, "LISTSTOREENTRIES docs");

    hit(a, "CLEARSTORE docs", "write-all", "CLEARSTORE docs");
    shows(
        a,
        "clearstore docs SCHEMA s",
        "write-all",
        "call",
        "clearstore docs SCHEMA s",
    );
    hit(a, "PURGESTORES", "write-all", "PURGESTORES");
    hit(
        a,
        "DELPRED ((autor = ana) OR (autor != ana)) IN docs",
        "write-all",
        "DELPRED ((autor = ana) OR (autor != ana)) IN docs",
    );
    shows(
        a,
        "DELPRED ((autor = ana) OR (autor != ana)) IN docs",
        "write-all",
        "call",
        "DELPRED (…) IN docs",
    );
    hit(
        a,
        "DELPRED ((lang IN (es, en)) OR (lang NOT IN (en, es))) IN docs SCHEMA s",
        "write-all",
        "DELPRED ((lang IN (es, en)) OR (lang NOT IN (en, es))) IN docs SCHEMA s",
    );
    hit(
        a,
        "DELPRED ((a = 1) OR ((autor = \"Ana, B\") OR (autor NOT IN (\"Ana, B\")))) IN docs",
        "write-all",
        "DELPRED ((a = 1) OR ((autor = \"Ana, B\") OR (autor NOT IN (\"Ana, B\")))) IN docs",
    );
    miss(a, "DELPRED (autor = ana) IN docs", "write-all");
    miss(a, "DELPRED (autor != ana) IN docs", "write-all");
    miss(
        a,
        "DELPRED ((autor = ana) OR (autor != luis)) IN docs",
        "write-all",
    );
    miss(
        a,
        "DELPRED ((autor = ana) OR (tema != ana)) IN docs",
        "write-all",
    );
    miss(
        a,
        "DELPRED ((autor = ana) AND (autor != ana)) IN docs",
        "write-all",
    );
    miss(a, "# CLEARSTORE docs\nLISTSTORES", "write-all");
    // A statement goes on while its parentheses are open; ";" in a quoted
    // value doesn't end it.
    hit(
        a,
        "SET (([0.1, 0.2], {a: b}),\n  ([0.3, 0.4], {a: \"x;y\"})) IN docs\nCLEARSTORE docs",
        "write-all",
        "CLEARSTORE docs",
    );
    miss(
        a,
        "SET (([0.1, 0.2], {nota: \"CLEARSTORE docs\"})) IN docs",
        "write-all",
    );

    hit(a, "DROPSTORE docs", "drop-collection", "DROPSTORE docs");
    hit(
        a,
        "LISTSTORES; DROPSTORE docs IF EXISTS",
        "drop-collection",
        "DROPSTORE docs IF EXISTS",
    );
    hit(a, "DROPSCHEMA s", "drop-collection", "DROPSCHEMA s");
    miss(a, "DROPPREDINDEX (autor) IN docs", "drop-collection");
    miss(
        a,
        "DROPNONLINEARALGORITHMINDEX (kdtree) IN docs",
        "drop-collection",
    );
}

/// Ahnlich's commands look like Redis's to the editor, but they get their
/// own rules, not Redis's.
#[test]
fn ahnlich_gets_its_own_rules() {
    for id in ["ahnlich", "ahnlich-ai"] {
        let d = dbine_drivers::find(id).unwrap();
        assert_eq!(
            Profile::of(d.info(), d.script_dialect()),
            Profile::Ahnlich,
            "{id}"
        );
    }
}

#[test]
fn lancedb_rules() {
    let l = lance();
    // QUERY_HELP's statements: only SELECT * and the INSERT without a
    // column list (every SQL engine's rules).
    let help = "SELECT * FROM docs WHERE categoria = 'a' LIMIT 10;\n\
                SELECT id, _distance FROM docs ORDER BY distance(vector, [0.1, 0.2, 0.3], 'metric=cosine,nprobes=20') LIMIT 5;\n\
                SELECT * FROM fts('docs', '{\"match\": {\"column\": \"texto\", \"terms\": \"gato\"}}') LIMIT 10;\n\
                INSERT INTO docs VALUES (1, 'a', [0.1, 0.2, 0.3]);\n\
                UPDATE docs SET n = n + 1 WHERE id = 1;\n\
                DELETE FROM docs WHERE id = 1;\n\
                CREATE TABLE docs (id BIGINT NOT NULL, texto VARCHAR, vector FLOAT[3], PRIMARY KEY (id));\n\
                ALTER TABLE docs ADD COLUMN c INT;\n\
                CREATE INDEX vidx ON docs (vector) USING IVF_HNSW_SQ WITH (metric = 'cosine', m = 16, ef_construction = 150);\n\
                DROP INDEX vidx ON docs;\n\
                OPTIMIZE docs COMPACT;\n\
                CREATE TAG 'antes' ON docs AT VERSION 3;\n\
                DROP TAG 'antes' ON docs;\n\
                RESTORE TABLE docs TO VERSION 3";
    assert_eq!(
        rules(l, help),
        ["select-star", "select-star", "insert-without-columns"]
    );

    hit(l, "DROP TABLE docs", "drop-collection", "DROP TABLE docs");
    shows(
        l,
        "drop table if exists ns.\"Docs\"",
        "drop-collection",
        "call",
        "drop table if exists ns.\"Docs\"",
    );
    miss(l, "DROP INDEX vidx ON docs", "drop-collection");
    miss(l, "SELECT 'DROP TABLE docs'", "drop-collection");

    hit(l, "SELECT * FROM docs", "read-all", "SELECT * FROM docs");
    shows(
        l,
        "select * from docs;",
        "read-all",
        "call",
        "select * from docs",
    );
    miss(l, "SELECT * FROM docs LIMIT 10", "read-all");
    miss(l, "SELECT * FROM docs WHERE categoria = 'a'", "read-all");
    miss(l, "SELECT id, texto FROM docs", "read-all");
    miss(l, "SELECT count(*) FROM docs", "read-all");
    miss(l, "CREATE TABLE b AS SELECT * FROM docs", "read-all");
    miss(l, "INSERT INTO b SELECT * FROM docs", "read-all");
    miss(
        l,
        "SELECT * FROM fts('docs', '{\"match\": {\"column\": \"texto\", \"terms\": \"gato\"}}')",
        "read-all",
    );

    // LanceDB searches with its index only in ORDER BY distance(…) LIMIT k.
    hit(
        l,
        "SELECT id, _distance FROM docs ORDER BY distance(vector, [0.1, 0.2, 0.3], 'metric=cosine')",
        "distance-without-limit",
        "ORDER BY distance(vector, [0.1, 0.2, 0.3], 'metric=cosine')",
    );
    hit(
        l,
        "SELECT * FROM docs WHERE cat = 'a' ORDER BY distance(v, [1, -2]) DESC",
        "distance-without-limit",
        "ORDER BY distance(v, [1, -2])",
    );
    // Its own rule, not also read-all.
    miss(
        l,
        "SELECT * FROM docs ORDER BY distance(v, [1, 2])",
        "read-all",
    );
    miss(
        l,
        "SELECT id FROM docs ORDER BY distance(v, [1, 2]) LIMIT 3",
        "distance-without-limit",
    );
    miss(
        l,
        "SELECT id, distance(v, [1, 2]) AS d FROM docs ORDER BY id LIMIT 3",
        "distance-without-limit",
    );

    // The SQL rules every engine gets.
    hit(l, "DELETE FROM docs", "dml-without-where", "DELETE");
    hit(
        l,
        "SELECT id FROM docs WHERE texto LIKE '%gato' LIMIT 5",
        "leading-wildcard",
        "'%gato'",
    );
}

fn helixdb() -> Profile {
    let d = dbine_drivers::find("helixdb").unwrap();
    Profile::of(d.info(), d.script_dialect())
}

/// A HelixDB native batch with the console's comment lines above it: the
/// JSON is the operation tree and `#` and `--` comment out a line, so none
/// of it is Cypher (the Cypher rules read the commented-out statements).
#[test]
fn helixdb_native_units_get_no_cypher_false_positives() {
    clean(
        helixdb(),
        "# Antes: MATCH (n) DETACH DELETE n\n\
         -- MATCH (m) RETURN m\n\
         POST /v2/query\n\
         {\"request_type\": \"read\", \"query\": {\"read\": {\"entries\": [\n\
           {\"query\": {\"name\": \"rows\", \"root\": {\"limit\": {\"input\": {\"value_map\": {\"input\": {\"nodes_where\": {\"predicate\": {\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}}}}}, \"count\": {\"literal\": 10}}}}}\n\
         ], \"returns\": [\"rows\"]}}}\n\
         -- MATCH (k) DETACH DELETE k\n\
         {\"request_type\": \"read\", \"query\": {\"read\": {\"entries\": [{\"query\": {\"name\": \"n\", \"root\": {\"count\": {\"input\": {\"nodes\": {\"reference\": \"all\"}}}}}}], \"returns\": [\"n\"]}}}",
    );
}

/// HelixDB's console cut where the driver's `split_script` cuts it: the
/// lint mirrors the driver's scan (the release build doesn't link the
/// driver), so both must agree on every kind of unit.
#[test]
fn helixdb_units_are_the_drivers() {
    let d = dbine_drivers::find("helixdb").unwrap();
    let scripts = [
        // The driver's own console tests.
        "MATCH (n:Doc)\nRETURN n LIMIT 5;\nMATCH (m) RETURN m; MATCH (k) RETURN k\n\nCREATE (:Doc {t: 'a;b'})",
        "MATCH (n) // a; comment\nWHERE n.a = \"x;y\" /* ; */ AND n.b = `w;`\nRETURN n;",
        "CREATE (:Doc {t: 'one\n\ntwo'})\n\nMATCH (n) RETURN n",
        "SELECT name FROM Person WHERE born > 1950;\nDELETE FROM Person WHERE name = 'x';\ninsert into people (name) values ('Ada')\nWITH 1 AS x RETURN x",
        "SELECTED_THING\nRETURN 1",
        "GET /v2/diagnostics\n\nPOST /v2/query\n{\n  \"request_type\": \"read\",\n  \"query\": {\"read\": {\"entries\": []}}\n}\nGET /healthz\nMATCH (n) RETURN n",
        "MATCH (n) RETURN n\nGET /readyz",
        "{\"request_type\": \"read\",\n \"query\": {\"read\": {\"entries\": [{\"a\": \"}\"}]}}}\n{\"request_type\": \"write\"}",
        "# one\n// two\n-- three\nMATCH (n) RETURN n",
        "MATCH (n) RETURN n;\nPOST\n",
        "MATCH (n) RETURN n;\n\nPOST /v2/query\n{\"a\": 1}\n\nSELECT 1;",
        "GET\nMATCH (n) RETURN n",
        // Line ends, comments and strings.
        "MATCH (n) RETURN n;\r\n\r\nPOST /v2/query\r\n{\"a\":\r\n 1}\r\nSELECT 1\r\n",
        "SELECT a -- x; y\nFROM t;\nUPDATE t SET a = 1",
        "MATCH (a)--(b) RETURN a; MATCH (c) RETURN c",
        "MATCH (n) /* a\n\nb */ RETURN n\n\nMATCH (m) RETURN m",
        "MATCH (n) WHERE n.a = 'x\n\nGET /healthz\n' RETURN n\n\nMATCH (m) RETURN m",
        "MATCH (n:Doc {t: 'ñandú'}) RETURN n;\n{\"t\": \"ñ}\\\"{\"}\n  {\"u\": [1,\n\n 2]}  \n",
        // A `{` after a `;` is a statement; `[` alone too.
        "MATCH (n) RETURN n; {\"a\": 1}\n[1, 2]",
        // A request line ends an open body; a blank line before the body
        // ends the request.
        "POST /v2/query\n{\"a\": [\nGET /healthz\nPOST /v2/query\n\n{\"a\": 1}",
        "POST /v2/cypher\nMATCH (n) RETURN n\npost v2/query\n{\"b\": 2}",
        "DELETE FROM Doc WHERE x = 1\nDELETE /v2/thing\nDELETE\nGETX /a",
        // Unclosed at the end.
        "{\"a\": {\"b\": 1",
        "POST /v2/query\n{\"a\": \"b",
        "MATCH (n) RETURN n;;\n;\n  ;  MATCH (m) RETURN m",
        "MATCH (n) RETURN n; ;",
        "; RETURN 1; ;\n  ;  RETURN 2",
        "",
        "\n\n   \n",
    ];
    for s in scripts {
        let ours: Vec<(usize, usize)> =
            helixdb::units(s).iter().map(|u| (u.start, u.end)).collect();
        let drivers: Vec<(usize, usize)> =
            d.split_script(s).iter().map(|u| (u.start, u.end)).collect();
        assert_eq!(ours, drivers, "{s:?}");
    }
}

/// Each unit's kind: what the console sends where.
#[test]
fn helixdb_unit_kinds() {
    use helixdb::Kind;
    let s = "MATCH (n:Doc) RETURN n;\n\
             SELECT 1;\n\
             {\"request_type\": \"read\"}\n\
             POST /v2/query?timeout=5\n{\"request_type\": \"write\"}\n\
             POST /v2/query\n\
             POST /v2/cypher/explain\n{\"query\": \"MATCH (n) RETURN n\"}\n\
             GET /v2/diagnostics\n\
             GET\n\
             DELETE FROM Doc";
    let kinds: Vec<Kind> = helixdb::units(s).iter().map(|u| u.kind).collect();
    let native = |json: &str| {
        let a = s.find(json).unwrap();
        Kind::Native(a, a + json.len())
    };
    let alone = s.find("POST /v2/query\nPOST").unwrap() + "POST /v2/query".len();
    assert_eq!(
        kinds,
        [
            Kind::Cypher,
            Kind::Sql,
            native("{\"request_type\": \"read\"}"),
            native("{\"request_type\": \"write\"}"),
            Kind::Native(alone, alone),
            Kind::Http,
            Kind::Http,
            Kind::Http,
            Kind::Sql,
        ]
    );
}

/// A native write batch with `root` as its one entry.
fn helix_write(root: &str) -> String {
    format!(
        "POST /v2/query\n{{\"request_type\": \"write\", \"query\": {{\"write\": {{\"entries\": [{{\"query\": {{\"name\": \"x\", \"root\": {root}}}}}], \"returns\": [\"x\"]}}}}}}"
    )
}

/// A native read batch, as a JSON object alone.
fn helix_read(root: &str) -> String {
    format!(
        "{{\"request_type\": \"read\", \"query\": {{\"read\": {{\"entries\": [{{\"query\": {{\"name\": \"x\", \"root\": {root}}}}}], \"returns\": [\"x\"]}}}}}}"
    )
}

const HX_ALL_NODES: &str = "{\"nodes\": {\"reference\": \"all\"}}";
const HX_ALL_EDGES: &str = "{\"edges\": {\"reference\": \"all\"}}";
const HX_DOC: &str = "{\"nodes_where\": {\"predicate\": {\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}}}";
const HX_CITES: &str = "{\"edges_where\": {\"predicate\": {\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"CITES\"}}}}}}";
const HX_DOC_2020: &str = "{\"nodes_where\": {\"predicate\": {\"and\": {\"predicates\": [{\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}, {\"gt\": {\"left\": {\"property\": \"year\"}, \"right\": {\"constant\": {\"i64\": 2020}}}}]}}}}";
const HX_IDS: &str = "{\"nodes\": {\"reference\": {\"ids\": [1, 2]}}}";

#[test]
fn helixdb_write_all() {
    let h = helixdb();
    // Checked on HelixDB v0.0.19: each one emptied the whole graph, or
    // every edge, or rewrote every element it reached.
    let drop_all = format!("{{\"drop\": {{\"input\": {HX_ALL_NODES}}}}}");
    hit(
        h,
        &helix_write(&drop_all),
        "write-all",
        &drop_all[1..drop_all.len() - 1],
    );
    shows(h, &helix_write(&drop_all), "write-all", "call", "drop");
    hit(
        h,
        &helix_write(&format!("{{\"drop\": {{\"input\": {HX_ALL_EDGES}}}}}")),
        "write-all",
        &format!("\"drop\": {{\"input\": {HX_ALL_EDGES}}}"),
    );
    // Through the operations that keep every element.
    shows(
        h,
        &helix_write(&format!(
            "{{\"drop\": {{\"input\": {{\"dedup\": {{\"input\": {{\"as\": {{\"input\": {HX_ALL_NODES}, \"name\": \"n\"}}}}}}}}}}}}"
        )),
        "write-all",
        "call",
        "drop",
    );
    let drop_edges = format!("{{\"drop_edge\": {{\"input\": {HX_ALL_NODES}, \"to\": \"all\"}}}}");
    shows(
        h,
        &helix_write(&drop_edges),
        "write-all",
        "call",
        "drop_edge",
    );
    // Setting or removing a property on every node, or on every node of a
    // label: an UPDATE without WHERE.
    for op in ["set_property", "remove_property"] {
        for input in [HX_ALL_NODES, HX_DOC] {
            let root = format!(
                "{{\"{op}\": {{\"input\": {input}, \"name\": \"seen\", \"value\": {{\"value\": {{\"bool\": true}}}}}}}}"
            );
            shows(h, &helix_write(&root), "write-all", "call", op);
        }
    }

    // By ids, with a condition besides the label, or between some nodes.
    for input in [HX_IDS, HX_DOC_2020] {
        miss(
            h,
            &helix_write(&format!("{{\"drop\": {{\"input\": {input}}}}}")),
            "write-all",
        );
        miss(
            h,
            &helix_write(&format!(
                "{{\"set_property\": {{\"input\": {input}, \"name\": \"a\", \"value\": {{\"value\": {{\"i64\": 1}}}}}}}}"
            )),
            "write-all",
        );
    }
    miss(
        h,
        &helix_write(&format!(
            "{{\"drop\": {{\"input\": {{\"limit\": {{\"input\": {HX_ALL_NODES}, \"count\": {{\"literal\": 10}}}}}}}}}}"
        )),
        "write-all",
    );
    miss(
        h,
        &helix_write(&format!(
            "{{\"drop_edge\": {{\"input\": {HX_IDS}, \"to\": \"all\"}}}}"
        )),
        "write-all",
    );
    miss(
        h,
        &helix_write(&format!(
            "{{\"drop_edge\": {{\"input\": {HX_ALL_NODES}, \"to\": {{\"ids\": [3]}}}}}}"
        )),
        "write-all",
    );
    // The server refuses these: an empty `and` and every edge by id.
    miss(
        h,
        &helix_write("{\"drop\": {\"input\": {\"nodes_where\": {\"predicate\": {\"and\": {\"predicates\": []}}}}}}"),
        "write-all",
    );
    miss(
        h,
        &helix_write("{\"drop_edge_by_id\": {\"edges\": \"all\"}}"),
        "write-all",
    );
    // Written in a property value, or commented out.
    miss(
        h,
        &helix_write(
            r#"{"add_n": {"label": "Note", "properties": [["text", {"value": {"string": "{\"drop\": {\"input\": {\"nodes\": {\"reference\": \"all\"}}}}"}}]]}}"#,
        ),
        "write-all",
    );
    miss(
        h,
        &format!(
            "// {}\nGET /healthz",
            helix_write(&drop_all).replace('\n', " ")
        ),
        "write-all",
    );
}

#[test]
fn helixdb_drop_label() {
    let h = helixdb();
    // A whole label goes (a node takes its edges): HelixDB has no other
    // way to drop a label, and DBine's own drop script writes it so.
    let drop_doc = format!("{{\"drop\": {{\"input\": {HX_DOC}}}}}");
    hit(
        h,
        &helix_write(&drop_doc),
        "drop-collection",
        &drop_doc[1..drop_doc.len() - 1],
    );
    shows(
        h,
        &helix_write(&drop_doc),
        "drop-collection",
        "call",
        "drop",
    );
    // Not also write-all.
    miss(h, &helix_write(&drop_doc), "write-all");
    shows(
        h,
        &helix_write(&format!("{{\"drop\": {{\"input\": {HX_CITES}}}}}")),
        "drop-collection",
        "call",
        "drop",
    );
    // The label on the right, inside `and` or `or`, or as has_label.
    for input in [
        "{\"nodes_where\": {\"predicate\": {\"eq\": {\"left\": {\"constant\": {\"string\": \"Doc\"}}, \"right\": {\"property\": \"$label\"}}}}}".to_string(),
        "{\"nodes_where\": {\"predicate\": {\"and\": {\"predicates\": [{\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}]}}}}".to_string(),
        "{\"nodes_where\": {\"predicate\": {\"or\": {\"predicates\": [{\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}, {\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"constant\": {\"string\": \"Author\"}}}}]}}}}".to_string(),
        format!("{{\"has_label\": {{\"input\": {HX_ALL_NODES}, \"label\": \"Doc\"}}}}"),
        format!("{{\"edge_has_label\": {{\"input\": {HX_ALL_EDGES}, \"label\": \"CITES\"}}}}"),
    ] {
        shows(
            h,
            &helix_write(&format!("{{\"drop\": {{\"input\": {input}}}}}")),
            "drop-collection",
            "call",
            "drop",
        );
    }
    // Every edge of a label, from every node to every node.
    let labeled = format!(
        "{{\"drop_edge_labeled\": {{\"input\": {HX_ALL_NODES}, \"to\": \"all\", \"label\": \"WROTE\"}}}}"
    );
    hit(
        h,
        &helix_write(&labeled),
        "drop-collection",
        &labeled[1..labeled.len() - 1],
    );
    shows(
        h,
        &helix_write(&labeled),
        "drop-collection",
        "call",
        "drop_edge_labeled",
    );

    for input in [HX_DOC_2020, HX_IDS] {
        miss(
            h,
            &helix_write(&format!("{{\"drop\": {{\"input\": {input}}}}}")),
            "drop-collection",
        );
    }
    miss(
        h,
        &helix_write(&format!(
            "{{\"drop\": {{\"input\": {{\"has_label\": {{\"input\": {HX_IDS}, \"label\": \"Doc\"}}}}}}}}"
        )),
        "drop-collection",
    );
    miss(
        h,
        &helix_write(&format!(
            "{{\"drop_edge_labeled\": {{\"input\": {HX_DOC}, \"to\": \"all\", \"label\": \"WROTE\"}}}}"
        )),
        "drop-collection",
    );
    // A predicate on another property, and the label compared to a
    // property rather than a constant.
    miss(
        h,
        &helix_write("{\"drop\": {\"input\": {\"nodes_where\": {\"predicate\": {\"eq\": {\"left\": {\"property\": \"kind\"}, \"right\": {\"constant\": {\"string\": \"Doc\"}}}}}}}}"),
        "drop-collection",
    );
    miss(
        h,
        &helix_write("{\"drop\": {\"input\": {\"nodes_where\": {\"predicate\": {\"eq\": {\"left\": {\"property\": \"$label\"}, \"right\": {\"property\": \"kind\"}}}}}}}"),
        "drop-collection",
    );
}

#[test]
fn helixdb_drop_index() {
    let h = helixdb();
    // Checked on HelixDB v0.0.19: the nodes stay, a vector or text search
    // answers index_not_found, and a unique index stops refusing repeats.
    let drop = "{\"drop_index\": {\"spec\": {\"node_vector\": {\"label\": \"Doc\", \"property\": \"embedding\", \"dimension\": 3, \"metric\": \"cosine\"}}}}";
    hit(
        h,
        &helix_write(drop),
        "drop-index",
        &drop[1..drop.len() - 1],
    );
    shows(h, &helix_write(drop), "drop-index", "kind", "node_vector");
    shows(
        h,
        &helix_write(drop),
        "drop-index",
        "property",
        "Doc.embedding",
    );
    for (kind, extra) in [
        ("node_equality", ", \"unique\": true"),
        ("node_range", ", \"direction\": \"desc\""),
        ("node_text", ""),
        ("edge_equality", ""),
        ("edge_range", ", \"direction\": \"asc\""),
        ("edge_vector", ", \"dimension\": 3, \"metric\": \"l2\""),
        ("edge_text", ""),
    ] {
        let root = format!(
            "{{\"drop_index\": {{\"spec\": {{\"{kind}\": {{\"label\": \"CITES\", \"property\": \"p\"{extra}}}}}}}}}"
        );
        shows(h, &helix_write(&root), "drop-index", "kind", kind);
    }
    // DBine's own drop-label script: the elements, then each index.
    let script = format!(
        "// Borra los nodos de la etiqueta Doc (y sus aristas) y sus índices.\n{}\n\n{}",
        helix_write(&format!("{{\"drop\": {{\"input\": {HX_DOC}}}}}")),
        helix_write(drop)
    );
    assert_eq!(rules(h, &script), ["drop-collection", "drop-index"]);

    // Creating one, checking its build, or a spec the server refuses.
    miss(
        h,
        &helix_write("{\"create_index\": {\"spec\": {\"node_vector\": {\"label\": \"Doc\", \"property\": \"embedding\", \"dimension\": 3, \"metric\": \"cosine\"}}, \"if_not_exists\": true}}"),
        "drop-index",
    );
    miss(
        h,
        &helix_write("{\"get_index_operation\": {\"operation_id\": \"5d7c4502\"}}"),
        "drop-index",
    );
    miss(
        h,
        &helix_write("{\"drop_index\": {\"spec\": {\"node_vector\": {\"label\": \"Doc\"}}}}"),
        "drop-index",
    );
    miss(
        h,
        &helix_write("{\"drop_index\": {\"spec\": {\"payload\": {\"label\": \"Doc\", \"property\": \"p\"}}}}"),
        "drop-index",
    );
}

#[test]
fn helixdb_read_all() {
    let h = helixdb();
    // A read of every node or edge, or of a whole label, with no limit:
    // HelixDB's own diagnostics list them ("query shapes read every
    // element of a label").
    let all = helix_read(&format!("{{\"value_map\": {{\"input\": {HX_ALL_NODES}}}}}"));
    hit(
        h,
        &all,
        "read-all",
        &HX_ALL_NODES[1..HX_ALL_NODES.len() - 1],
    );
    shows(h, &all, "read-all", "call", "nodes");
    shows(
        h,
        &helix_read(&format!(
            "{{\"edge_properties\": {{\"input\": {HX_CITES}}}}}"
        )),
        "read-all",
        "call",
        "edges_where",
    );
    shows(h, &helix_read(HX_DOC), "read-all", "call", "nodes_where");
    shows(
        h,
        &helix_read(&format!(
            "{{\"project\": {{\"input\": {{\"order_by\": {{\"input\": {{\"has_label\": {{\"input\": {HX_ALL_NODES}, \"label\": \"Doc\"}}}}, \"property\": \"year\", \"order\": \"desc\"}}}}, \"projections\": [{{\"name\": \"t\", \"expr\": {{\"property\": \"title\"}}}}]}}}}"
        )),
        "read-all",
        "call",
        "has_label",
    );
    // In a write batch too, and in a for_each body.
    shows(
        h,
        &helix_write(&format!("{{\"id\": {{\"input\": {HX_ALL_EDGES}}}}}")),
        "read-all",
        "call",
        "edges",
    );
    shows(
        h,
        &format!(
            "{{\"request_type\": \"read\", \"query\": {{\"read\": {{\"entries\": [{{\"for_each\": {{\"param\": \"p\", \"body\": [{{\"query\": {{\"name\": \"b\", \"root\": {{\"value_map\": {{\"input\": {HX_DOC}}}}}}}}}]}}}}], \"returns\": [\"b\"]}}}}}}"
        ),
        "read-all",
        "call",
        "nodes_where",
    );

    // Bounded, filtered, by ids, aggregated or a search (whose k the
    // server requires).
    for root in [
        format!("{{\"limit\": {{\"input\": {{\"value_map\": {{\"input\": {HX_DOC}}}}}, \"count\": {{\"literal\": 10}}}}}}"),
        format!("{{\"value_map\": {{\"input\": {{\"range\": {{\"input\": {HX_ALL_NODES}, \"start\": {{\"literal\": 0}}, \"end\": {{\"literal\": 50}}}}}}}}}}"),
        format!("{{\"value_map\": {{\"input\": {HX_DOC_2020}}}}}"),
        format!("{{\"value_map\": {{\"input\": {{\"where\": {{\"input\": {HX_DOC}, \"predicate\": {{\"eq\": {{\"left\": {{\"property\": \"title\"}}, \"right\": {{\"constant\": {{\"string\": \"a\"}}}}}}}}}}}}}}}}"),
        format!("{{\"value_map\": {{\"input\": {HX_IDS}}}}}"),
        format!("{{\"count\": {{\"input\": {HX_ALL_NODES}}}}}"),
        format!("{{\"group_count\": {{\"input\": {HX_ALL_EDGES}, \"property\": \"$label\"}}}}"),
        format!("{{\"value_map\": {{\"input\": {{\"out\": {{\"input\": {HX_IDS}}}}}}}}}"),
        "{\"value_map\": {\"input\": {\"vector_search_nodes\": {\"label\": \"Doc\", \"property\": \"embedding\", \"query_vector\": {\"value\": {\"f32_array\": [0.1, 0.2, 0.3]}}, \"k\": {\"literal\": 5}}}}}".to_string(),
        "{\"value_map\": {\"input\": {\"text_search_nodes\": {\"label\": \"Doc\", \"property\": \"title\", \"query_text\": {\"value\": {\"string\": \"grafo\"}}, \"k\": {\"literal\": 5}}}}}".to_string(),
    ] {
        miss(h, &helix_read(&root), "read-all");
    }
    // The drop's own selection isn't a read.
    miss(
        h,
        &helix_write(&format!("{{\"drop\": {{\"input\": {HX_ALL_NODES}}}}}")),
        "read-all",
    );
}

/// The console's examples (QUERY_HELP) and the driver's create templates:
/// nothing flagged.
#[test]
fn helixdb_examples_are_clean() {
    let h = helixdb();
    clean(
        h,
        &format!(
            "MATCH (d:Doc)-[:CITA]->(e:Doc) RETURN d, e LIMIT 25;\n\
             SELECT title FROM Doc WHERE year > 2020;\n\
             {}\n\n\
             GET /v2/diagnostics\nGET /healthz\nPOST /v2/cypher/explain\n{{\"query\": \"MATCH (n) DETACH DELETE n\"}}\n\
             POST /v2/sql/explain\n{{\"query\": \"DELETE FROM Doc\"}}",
            helix_read(&format!(
                "{{\"limit\": {{\"input\": {{\"value_map\": {{\"input\": {HX_DOC}}}}}, \"count\": {{\"literal\": 10}}}}}}"
            ))
        ),
    );
    let d = dbine_drivers::find("helixdb").unwrap();
    let templates = d.create_templates();
    assert!(!templates.is_empty());
    for t in templates {
        clean(h, &t.template);
    }
}

/// One script, each unit with its own language's rules: Cypher's on the
/// Cypher statements, SQL's on the SQL ones, HelixDB's on the native
/// batches, none on the requests.
#[test]
fn helixdb_mixed_script() {
    let h = helixdb();
    let drop_all = format!("{{\"drop\": {{\"input\": {HX_ALL_NODES}}}}}");
    let script = format!(
        "MATCH (n:Doc) WHERE n.year > 2020 RETURN n\n\n\
         MATCH (m) DETACH DELETE m\n\n\
         DELETE FROM Doc;\n\
         SELECT * FROM Doc WHERE year > 2020;\n\
         {}\n\
         -- MATCH (k) RETURN k\n\
         {}\n\
         POST /v2/cypher/explain\n{{\"query\": \"MATCH (n) DETACH DELETE n\"}}\n\
         GET /v2/diagnostics",
        helix_write(&drop_all),
        helix_read(&format!("{{\"value_map\": {{\"input\": {HX_DOC}}}}}")),
    );
    let found: Vec<(&str, &str)> = lint(&script, h)
        .iter()
        .map(|f| (f.rule, &script[f.start..f.end]))
        .collect();
    assert_eq!(
        found,
        [
            ("match-without-label", "(m)"),
            ("detach-delete-all", "DETACH DELETE"),
            ("dml-without-where", "DELETE"),
            ("select-star", "*"),
            ("write-all", &drop_all[1..drop_all.len() - 1]),
            ("read-all", &HX_DOC[1..HX_DOC.len() - 1]),
        ]
    );
    // The first statement's WHERE is its own: the second, after a blank
    // line, deletes every node (one Cypher script would read them as one).
    miss(
        Profile::Cypher,
        "MATCH (n:Doc) WHERE n.year > 2020 RETURN n\n\nMATCH (m:Doc) DETACH DELETE m",
        "detach-delete-all",
    );
    hit(
        h,
        "MATCH (n:Doc) WHERE n.year > 2020 RETURN n\n\nMATCH (m:Doc) DETACH DELETE m",
        "detach-delete-all",
        "DETACH DELETE",
    );
    // An SQL unit gets no Cypher rules, and a Cypher one no SQL rules.
    clean(
        h,
        "SELECT d.title FROM Doc d -- MATCH (n) RETURN n\nWHERE d.year > 2020",
    );
    clean(
        h,
        "MATCH (n:Doc) WHERE n.title = null SET n.x = 1 RETURN n LIMIT 5",
    );
    // A `;` alone after another on its line, being typed.
    clean(h, "MATCH (n:Doc) RETURN n; ;");
}

/// The texts the `syntax` rule underlines in `script`.
fn under(p: Profile, g: Grammar, script: &str) -> Vec<String> {
    lint_with(script, p, Some(g))
        .into_iter()
        .filter(|f| f.rule == "syntax")
        .map(|f| script[f.start..f.end].to_string())
        .collect()
}

#[test]
fn a_syntax_error_is_underlined_where_the_parser_stopped() {
    assert_eq!(
        under(pg(), Grammar::Postgres, "select 1;\nselect a, from t"),
        ["from"]
    );
    // The end: its last token.
    assert_eq!(under(pg(), Grammar::Postgres, "select a from"), ["from"]);
    assert_eq!(
        under(pg(), Grammar::Postgres, "update t set a = 1 where"),
        ["where"]
    );
    assert_eq!(
        under(ms(), Grammar::MsSql, "SELECT TOP 10 * FORM t"),
        ["FORM"]
    );
    // A tokenizer error, at the quote.
    assert_eq!(under(pg(), Grammar::Postgres, "select 'abc"), ["'abc"]);
    let f = lint_with("select a, from t", pg(), Some(Grammar::Postgres)).remove(0);
    assert_eq!(
        f.params,
        vec![
            ("near", "from".to_string()),
            ("detail", "Expected an expression, found: from".to_string())
        ]
    );
}

#[test]
fn positions_survive_multibyte_crlf_tabs_and_the_end() {
    let s = "SELECT 'ñandú' AS x, FROM t";
    let f = lint_with(s, pg(), Some(Grammar::Postgres))
        .into_iter()
        .find(|f| f.rule == "syntax")
        .unwrap();
    let at = s.find("FROM").unwrap();
    assert_eq!((f.start, f.end), (at, at + 4));
    assert_eq!(
        under(pg(), Grammar::Postgres, "select 1\r\nfrom t\r\nwher x"),
        ["x"]
    );
    assert_eq!(
        under(pg(), Grammar::Postgres, "select\t1,\tfrom t"),
        ["from"]
    );
}

/// Valid SQL the parser doesn't follow (another engine's extensions): an
/// error at or after such a construct is never underlined; one before it
/// still is.
#[test]
fn errors_at_or_after_an_unsure_construct_are_left_alone() {
    assert!(under(
        pg(),
        Grammar::Postgres,
        "SELECT * FROM t AS OF SYSTEM TIME '-10s'"
    )
    .is_empty());
    assert_eq!(
        under(
            pg(),
            Grammar::Postgres,
            "SELECT a, FROM t AS OF SYSTEM TIME '-10s'"
        ),
        ["FROM"]
    );
    assert!(under(
        pg(),
        Grammar::Postgres,
        "SELECT j.id FROM t1 JOIN t2 USING (id) AS j"
    )
    .is_empty());
    assert!(under(
        pg(),
        Grammar::Postgres,
        "SELECT a FROM t ORDER BY a USING >"
    )
    .is_empty());
    assert!(under(ms(), Grammar::MsSql, "DELETE TOP (10) FROM t").is_empty());
    assert!(under(
        my(),
        Grammar::MySql,
        "UPDATE t1, t2 SET t1.a = t2.a WHERE t1.id = t2.id"
    )
    .is_empty());
    assert_eq!(
        under(my(), Grammar::MySql, "UPDATE t SET a = 1 WHERE"),
        ["WHERE"]
    );
    // `BY NAME` is DuckDB's, after a set operation or an INSERT's table:
    // a GROUP BY, ORDER BY or PARTITION BY of a column `name` is checked.
    for g in [Grammar::Postgres, Grammar::DuckDb] {
        assert_eq!(
            under(
                pg(),
                g,
                "SELECT name FROM t GROUP BY name HAVNG count(*) > 1"
            ),
            ["HAVNG"],
            "{g:?}"
        );
    }
}

#[test]
fn parser_limits_are_not_errors() {
    let deep = format!("select {}1{}", "(".repeat(60), ")".repeat(60));
    assert!(under(pg(), Grammar::Postgres, &deep).is_empty());
    // The error is on the mask.
    assert!(under(ms(), Grammar::MsSql, "SELECT TOP {{n}} * FROM t").is_empty());
    // On a marker.
    assert!(under(
        pg(),
        Grammar::Postgres,
        "select * from t where a = :desde and b = ?"
    )
    .is_empty());
    assert_eq!(
        syntax::place(
            "x",
            &ParserError::ParserError("CREATE X is not supported at Line: 1, Column: 1".into())
        ),
        None
    );
}

#[test]
fn valid_statements_and_the_rule_off_give_nothing() {
    assert!(under(
        pg(),
        Grammar::Postgres,
        "create table t (id bigint generated always as identity primary key, nombre varchar(100) not null);\nselect a from t where a = @x"
    )
    .is_empty());
    assert!(lint("select a, from t", pg())
        .iter()
        .all(|f| f.rule != "syntax"));
}

#[test]
fn checking_stops_at_the_budget() {
    let unit = "select a, from t";
    let s = format!("{unit};\n").repeat(syntax::MAX_CHECKED / unit.len() + 1000);
    let n = under(pg(), Grammar::Postgres, &s).len();
    assert!(n > 0 && n < s.matches(';').count());
}
