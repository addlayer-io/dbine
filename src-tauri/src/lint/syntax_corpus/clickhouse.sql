-- source: crates/drivers/clickhouse/tests/backup.rs
-- line 60
CREATE TABLE dbine_bk.t (id Int32, s String) ENGINE = MergeTree ORDER BY id; INSERT INTO dbine_bk.t VALUES (1, 'a'), (2, 'b');

-- source: crates/drivers/clickhouse/tests/compare.rs
-- line 49
CREATE TABLE eventos (
    id UInt64, x String, d Date, s String,
    INDEX ix x TYPE bloom_filter(0.01) GRANULARITY 3,
    INDEX ix_ng lower(x) TYPE ngrambf_v1(3, 256, 2, 0) GRANULARITY 1,
    INDEX ix_tok s TYPE tokenbf_v1(512, 3, 0) GRANULARITY 2,
    INDEX ix_d d TYPE minmax GRANULARITY 1,
    INDEX ix_set (id, d) TYPE set(100) GRANULARITY 4,
    INDEX ix_txt s TYPE text(tokenizer = 'splitByNonAlpha'),
    PROJECTION p_x (SELECT x, count() GROUP BY x),
    CONSTRAINT c_id CHECK id > 0 AND x != 'a,b',
    CONSTRAINT c_d ASSUME d > '2000-01-01'
) ENGINE = MergeTree ORDER BY id;
-- line 64
CREATE TABLE eventos (
    id UInt64, x String, d Date, s String,
    INDEX ix x TYPE bloom_filter(0.05) GRANULARITY 3,
    INDEX ix_d d TYPE set(10) GRANULARITY 2,
    INDEX ix_viejo s TYPE minmax GRANULARITY 1,
    PROJECTION p_x (SELECT * ORDER BY d),
    CONSTRAINT c_id CHECK id > 5,
    CONSTRAINT c_sobra CHECK id < 100
) ENGINE = MergeTree ORDER BY id;
INSERT INTO eventos VALUES (10, 'z', '2020-01-01', 'hola mundo');
-- line 92
create database;

-- source: crates/drivers/clickhouse/tests/dependents.rs
-- line 81
CREATE DATABASE FMT_a;
         CREATE DATABASE FMT_b;
         CREATE TABLE FMT_a.src (id UInt64, v String) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.dst (id UInt64, v String) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.src_old (id UInt64) ENGINE = MergeTree ORDER BY id;
         CREATE VIEW FMT_a.vw AS SELECT id FROM FMT_a.src;
         CREATE VIEW FMT_a.vcol AS SELECT id, v FROM FMT_a.src;
         CREATE VIEW FMT_a.vlong AS SELECT id FROM FMT_a.src_old;
         CREATE VIEW FMT_b.vfar AS SELECT id FROM FMT_a.src;
         CREATE MATERIALIZED VIEW FMT_a.mv TO FMT_a.dst AS SELECT id, v FROM FMT_a.src;
         CREATE VIEW FMT_a.vdst AS SELECT id FROM FMT_a.dst;
         CREATE DICTIONARY FMT_a.dict (id UInt64, v String) PRIMARY KEY id
           SOURCE(CLICKHOUSE(TABLE 'src' DB 'FMT_a')) LAYOUT(FLAT()) LIFETIME(0);
         CREATE TABLE FMT_a.withdict (id UInt64, v String DEFAULT dictGet('FMT_a.dict', 'v', id))
           ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.buf AS FMT_a.src ENGINE = Buffer('FMT_a', 'src', 1, 10, 100, 10000, 1000000, 10000000, 100000000);
         CREATE TABLE FMT_a.dist AS FMT_a.src ENGINE = Distributed('default', 'FMT_a', 'src', rand());
         CREATE TABLE FMT_a.unrelated (id UInt64) ENGINE = MergeTree ORDER BY id;

-- source: crates/drivers/clickhouse/tests/health.rs
-- line 51
CREATE TABLE dbine_health.eventos (id UInt64) ENGINE = MergeTree ORDER BY id;
-- line 57
INSERT INTO dbine_health.eventos SELECT number FROM numbers(600)
         SETTINGS max_block_size = 1, max_insert_block_size = 1, min_insert_block_size_rows = 0, min_insert_block_size_bytes = 0;
-- line 64
CREATE TABLE dbine_health.ventas (id UInt64) ENGINE = MergeTree ORDER BY id;
-- line 67
INSERT INTO dbine_health.ventas VALUES (1);
-- line 70
ALTER TABLE dbine_health.ventas DETACH PART 'all_1_1_0';
-- line 76
CREATE TABLE dbine_health.precios (id UInt64, v UInt64) ENGINE = MergeTree ORDER BY id;
-- line 79
INSERT INTO dbine_health.precios VALUES (1, 1);
-- line 82
ALTER TABLE dbine_health.precios UPDATE v = throwIf(id > 0, 'dbine falla') WHERE 1;

-- source: crates/drivers/clickhouse/tests/index_usage.rs
-- line 48
CREATE DATABASE IF NOT EXISTS dbine_ixu;
-- line 55
CREATE TABLE ixu_t (id UInt32, a UInt32, b String,
             INDEX ixu_a a TYPE minmax GRANULARITY 1,
             INDEX ixu_b b TYPE bloom_filter GRANULARITY 2)
         ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 64;
-- line 63
INSERT INTO ixu_t SELECT number, number * 3, toString(number) FROM numbers(5000);
-- line 147
CREATE STREAM ixu_tp (id uint32, a uint32, b string, INDEX ixu_a a TYPE minmax GRANULARITY 1) ORDER BY id;
-- line 148
INSERT INTO ixu_tp (id, a, b) SELECT number, number * 3, to_string(number) FROM numbers(500);

-- source: crates/drivers/clickhouse/tests/integration.rs
-- line 63
DROP DATABASE IF EXISTS dbine_it; CREATE DATABASE dbine_it;
         CREATE TABLE dbine_it.t (id UInt64, name Nullable(String), d Decimal(10,2) DEFAULT 1.5, big Int64) ENGINE = MergeTree ORDER BY id;
         INSERT INTO dbine_it.t SELECT number, toString(number), number / 4, 9007199254740993 FROM numbers(20);
         CREATE VIEW dbine_it.v AS SELECT id FROM dbine_it.t;
         CREATE MATERIALIZED VIEW dbine_it.mv ENGINE = MergeTree ORDER BY id AS SELECT id FROM dbine_it.t;
         CREATE DICTIONARY dbine_it.dict (id UInt64, name String) PRIMARY KEY id SOURCE(CLICKHOUSE(TABLE 't' DB 'dbine_it')) LAYOUT(FLAT()) LIFETIME(0);
         CREATE FUNCTION IF NOT EXISTS dbine_twice AS (x) -> x * 2;
-- line 132
CREATE TEMPORARY TABLE tmp (a UInt8); INSERT INTO tmp VALUES (1);
-- line 138
SELECT count() FROM tmp;
-- line 170
SELECT count() FROM numbers(100000000000) WHERE sleepEachRow(0) = 0 SETTINGS max_block_size = 1000;
-- line 188
SELECT count() FROM t;
-- line 195
DROP FUNCTION dbine_twice; DROP DATABASE dbine_it;
-- line 218
DROP STREAM IF EXISTS dbine_s; CREATE STREAM dbine_s (a int64, b string);
         INSERT INTO dbine_s (a, b) VALUES (1, 'x'), (2, 'y'), (3, 'z');
-- line 244
DROP STREAM dbine_s;
-- line 261
DROP STREAM IF EXISTS dbine_r; CREATE RANDOM STREAM dbine_r (a int64 DEFAULT rand()) SETTINGS eps = 100;
-- line 269
SELECT a FROM dbine_r;
-- line 275
DROP STREAM dbine_r;
-- line 289
DROP TABLE IF EXISTS dbine_plan_a;
         CREATE TABLE dbine_plan_a (id UInt64, g UInt8) ENGINE = MergeTree ORDER BY id;
         INSERT INTO dbine_plan_a SELECT number, number % 10 FROM numbers(200000);
-- line 300
SELECT g, count() FROM dbine_plan_a WHERE id < 1000 GROUP BY g; TRUNCATE TABLE dbine_plan_a;
-- line 323
SELECT count() FROM dbine_plan_a;
-- line 334
SELECT count() FROM dbine_plan_a WHERE g = 3;
-- line 358
DROP TABLE dbine_plan_a;
-- line 393
CREATE TABLE ev (
            id UInt64 COMMENT 'clave',
            ver UInt32,
            d DateTime DEFAULT now(),
            day Date MATERIALIZED toDate(d),
            txt Nullable(String) CODEC(ZSTD(1)),
            lc LowCardinality(Nullable(String)),
            tags Array(String),
            INDEX ix_txt txt TYPE bloom_filter(0.01) GRANULARITY 4
         ) ENGINE = ReplacingMergeTree(ver) PARTITION BY toYYYYMM(d) PRIMARY KEY id ORDER BY (id, d)
           TTL d + INTERVAL 1 YEAR SETTINGS index_granularity = 4096 COMMENT 'Eventos';
         CREATE TABLE plain (a String, b Int32) ENGINE = Memory;
         CREATE VIEW v AS SELECT 1;
-- line 540
SELECT txt FROM ev WHERE id = 1;
-- line 590
DROP STREAM IF EXISTS kv; DROP STREAM IF EXISTS ap;
-- line 661
DROP STREAM kv; DROP STREAM ap;
-- line 678
SELECT sleep(2);
-- line 680
SELECT sleepEachRow(1) FROM numbers(3);
-- line 776
CREATE DATABASE IF NOT EXISTS FMT_db;
-- line 791
SELECT sleep(0.6), 1 AS FMT_marker_slow;
-- line 797
SELECT 1 AS FMT_marker_fast;
-- line 802
SELECT 2 AS FMT_marker_other;
-- line 877
SET max_threads = 3;
SELECT 'it\'s; ok' AS a, $h$x;y$h$ AS b;
SELECT getSetting('max_threads');
SELEC 1;
-- line 928
CREATE DATABASE IF NOT EXISTS dbine_use_db2;
-- line 932
USE `dbine_use_db2`;
SELECT currentDatabase();
-- line 941
USE default;
-- line 942
SELECT currentDatabase();
-- line 949
DROP DATABASE dbine_use_db2;

-- source: crates/drivers/clickhouse/tests/jobs.rs
-- line 122
CREATE DATABASE dbine_test_jobs_ch;
         CREATE TABLE dbine_test_jobs_ch.src (id UInt64) ENGINE = MergeTree ORDER BY id;
         INSERT INTO dbine_test_jobs_ch.src SELECT number FROM numbers(10);
         CREATE MATERIALIZED VIEW dbine_test_jobs_ch.dbine_test_jobs_mv REFRESH EVERY 1 HOUR
           ENGINE = MergeTree ORDER BY c COMMENT 'cada hora'
           AS SELECT count() AS c FROM dbine_test_jobs_ch.src;
         CREATE TABLE dbine_test_jobs_ch.dst (c UInt64) ENGINE = MergeTree ORDER BY c;
         CREATE MATERIALIZED VIEW dbine_test_jobs_ch.dbine_test_jobs_append
           REFRESH AFTER 30 MINUTE APPEND TO dbine_test_jobs_ch.dst
           AS SELECT count() AS c FROM dbine_test_jobs_ch.src;
-- line 198
CREATE MATERIALIZED VIEW dbine_test_jobs_ch.dbine_test_jobs_reader REFRESH EVERY 1 HOUR
           ENGINE = MergeTree ORDER BY c
           AS SELECT c FROM dbine_test_jobs_ch.dbine_test_jobs_mv;
-- line 241
CREATE MATERIALIZED VIEW dbine_test_jobs_ch.dbine_test_jobs_slow REFRESH EVERY 1 YEAR
           ENGINE = Memory EMPTY
           AS SELECT count() AS c FROM numbers(100000000000) WHERE NOT ignore(sipHash64(number));
-- line 286
CREATE DATABASE dbine_test_jobs_ch24;
             SET allow_experimental_refreshable_materialized_view = 1;
             CREATE MATERIALIZED VIEW dbine_test_jobs_ch24.dbine_test_jobs_mv REFRESH EVERY 1 HOUR
               ENGINE = MergeTree ORDER BY c AS SELECT count() AS c FROM numbers(10);
-- line 348
CREATE TASK default.dbine_test_jobs_task SCHEDULE 1h TIMEOUT 30s AS SELECT 1 AS x;
-- line 425
CREATE TASK default.dbine_test_jobs_ro SCHEDULE 1h TIMEOUT 30s AS SELECT 1 AS x;

-- source: crates/drivers/clickhouse/tests/lineage.rs
-- line 50
CREATE DATABASE FMT_a;
         CREATE DATABASE FMT_b;
         CREATE TABLE FMT_a.src (id UInt64, v String) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.dst (id UInt64, v String) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.loose (id UInt64) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_b.other (id UInt64, w String) ENGINE = MergeTree ORDER BY id;
         CREATE VIEW FMT_a.v AS SELECT s.id, o.w FROM FMT_a.src AS s JOIN FMT_b.other AS o ON o.id = s.id;
         CREATE MATERIALIZED VIEW FMT_a.mv TO FMT_a.dst AS SELECT id, v FROM FMT_a.src;
         CREATE DICTIONARY FMT_a.dict (id UInt64, v String) PRIMARY KEY id
           SOURCE(CLICKHOUSE(TABLE 'src' DB 'FMT_a')) LAYOUT(FLAT()) LIFETIME(0);
         CREATE TABLE FMT_a.withdict (id UInt64, v String DEFAULT dictGet('FMT_a.dict', 'v', id))
           ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.buf AS FMT_a.src ENGINE = Buffer('FMT_a', 'src', 1, 10, 100, 10000, 1000000, 10000000, 100000000);

-- source: crates/drivers/clickhouse/tests/objects_page.rs
-- line 95
CREATE TABLE `FMT_t` (id UInt64, v String) ENGINE = Memory;
-- line 97
CREATE VIEW `dbine_pages_v_FMT_i` AS SELECT 1 AS x;
-- line 99
CREATE MATERIALIZED VIEW `dbine_pages_mv_a` ENGINE = Memory AS SELECT id FROM `dbine_pages_t_00`;
-- line 102
CREATE DICTIONARY `dbine_pages_dict_a` (id UInt64, v String) PRIMARY KEY id SOURCE(CLICKHOUSE(TABLE 'dbine_pages_t_01')) LAYOUT(FLAT()) LIFETIME(0);
-- line 108
CREATE FUNCTION `FMT_f` AS (x) -> x + 1;
-- line 126
CREATE STREAM `FMT_t` (id int);
-- line 128
CREATE RANDOM STREAM `dbine_pages_r_a` (id int);
-- line 130
CREATE STREAM `dbine_pages_mt_a` (id int) ENGINE = MergeTree() ORDER BY id;
-- line 133
CREATE VIEW `dbine_pages_v_FMT_i` AS SELECT id FROM table(`dbine_pages_t_00`);
-- line 136
CREATE MATERIALIZED VIEW `dbine_pages_mv_a` AS SELECT id FROM `dbine_pages_t_00`;
-- line 141
CREATE FUNCTION `FMT_f` AS (x) -> x + 1;
-- line 327
CREATE DATABASE dbine_pages;

-- source: crates/drivers/clickhouse/tests/old_server.rs
-- line 188
CREATE TABLE default.FMT_name (id UInt64, nums Array(Float64)) ENGINE = MergeTree ORDER BY id;
             INSERT INTO default.FMT_name VALUES (1, [0.5, 2]);

-- source: crates/drivers/clickhouse/tests/permissions.rs
-- line 62
CREATE USER dbine_perm_one IDENTIFIED BY 'one';
-- line 64
CREATE USER dbine_perm_ltd IDENTIFIED BY 'ltd';
-- line 66
CREATE USER dbine_perm_ro IDENTIFIED BY 'ro' SETTINGS readonly = 2;
-- line 84
CREATE TABLE e INSERT;

-- source: crates/drivers/clickhouse/tests/properties.rs
-- line 45
CREATE TABLE dbine_props.t (id UInt32) ENGINE = MergeTree ORDER BY id;
-- line 52
INSERT INTO dbine_props.t SELECT number FROM numbers(1000);

-- source: crates/drivers/clickhouse/tests/references.rs
-- line 108
CREATE DATABASE FMT_a;
         CREATE DATABASE FMT_b;
         CREATE TABLE FMT_a.src (id UInt64, v String) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.dst (id UInt64, v String) ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_b.other (id UInt64, w String) ENGINE = MergeTree ORDER BY id;
         CREATE VIEW FMT_a.v AS SELECT s.id, o.w FROM FMT_a.src AS s JOIN FMT_b.other AS o ON o.id = s.id;
         CREATE MATERIALIZED VIEW FMT_a.mv TO FMT_a.dst AS SELECT id, v FROM FMT_a.src;
         CREATE DICTIONARY FMT_a.dict (id UInt64, v String) PRIMARY KEY id
           SOURCE(CLICKHOUSE(TABLE 'src' DB 'FMT_a')) LAYOUT(FLAT()) LIFETIME(0);
         CREATE TABLE FMT_a.withdict (id UInt64, v String DEFAULT dictGet('FMT_a.dict', 'v', id))
           ENGINE = MergeTree ORDER BY id;
         CREATE TABLE FMT_a.dist AS FMT_a.src ENGINE = Distributed('FMT_cluster', 'FMT_a', 'src', rand());
         CREATE TABLE FMT_a.mrg AS FMT_a.src ENGINE = Merge('FMT_a', '^src$');
         CREATE TABLE FMT_a.buf AS FMT_a.src ENGINE = Buffer('FMT_a', 'src', 1, 10, 100, 10000, 1000000, 10000000, 100000000);
         CREATE TABLE FMT_a.my (id UInt64, v String)
           ENGINE = MySQL('mysql.example:3306', 'erp', 'clients', 'u', 'not-a-real-password');
         CREATE VIEW FMT_a.vremote AS SELECT * FROM remote('127.0.0.1:9000', 'FMT_b', 'other', 'FMT_user', 'FMT_pw');
         CREATE FUNCTION FMT_func AS (x) -> x * 2;
-- line 347
CREATE STREAM FMT_p_s (id uint64);
         CREATE STREAM FMT_p_t (id uint64);
         CREATE VIEW FMT_p_v AS SELECT id FROM FMT_p_s;
         CREATE MATERIALIZED VIEW FMT_p_mv INTO FMT_p_t AS SELECT id FROM FMT_p_s;

-- source: crates/drivers/clickhouse/tests/rename.rs
-- line 176
CREATE DATABASE dbine_rename ENGINE = Atomic;
-- line 179
CREATE TABLE t (id UInt64, pepe String, fecha Date, INDEX ix_pepe pepe TYPE bloom_filter GRANULARITY 1, CONSTRAINT ck_pepe CHECK length(pepe) < 100) ENGINE = MergeTree PARTITION BY toYYYYMM(fecha) ORDER BY id;
-- line 181
CREATE TABLE t3 (id UInt64, pepe String) ENGINE = MergeTree ORDER BY id;
-- line 182
CREATE TABLE dest (id UInt64, pepe String) ENGINE = MergeTree ORDER BY id;
-- line 183
CREATE VIEW v AS SELECT id, pepe FROM t;
-- line 184
CREATE VIEW v_otra AS SELECT id, pepe FROM t3;
-- line 185
CREATE MATERIALIZED VIEW mv TO dest AS SELECT id, pepe FROM t;
-- line 186
INSERT INTO t VALUES (1, 'a', '2024-01-01');
-- line 251
INSERT INTO Tabla VALUES (2, 'b', '2024-01-01');
-- line 287
CREATE DICTIONARY dic (id UInt64, nuevo String) PRIMARY KEY id SOURCE(CLICKHOUSE(TABLE 'Tabla' DB 'dbine_rename')) LAYOUT(FLAT()) LIFETIME(0);
-- line 348
CREATE STREAM rn_s (id uint64, pepe string);
-- line 349
CREATE VIEW rn_v AS SELECT id, pepe FROM rn_s;

-- source: crates/drivers/clickhouse/tests/scheduler.rs
-- line 230
CREATE DATABASE dbine_test_sched_ch;
             CREATE DATABASE dbine_test_sched_ch2;
             CREATE TABLE dbine_test_sched_ch.src (id UInt64) ENGINE = MergeTree ORDER BY id;
             INSERT INTO dbine_test_sched_ch.src SELECT number FROM numbers(10);
             CREATE TABLE dbine_test_sched_ch.dst (c UInt64) ENGINE = MergeTree ORDER BY c;
-- line 336
ALTER TABLE `dbine_test_sched_ch`.`dbine_test_sched_mv` MODIFY QUERY
SELECT count() + 1;
-- line 518
CREATE SETTINGS PROFILE dbine_test_sched_ro SETTINGS readonly = 1;
             CREATE USER dbine_test_sched_ro IDENTIFIED BY 'Pw_sched_ro1' SETTINGS PROFILE 'dbine_test_sched_ro';
             GRANT SELECT ON *.* TO dbine_test_sched_ro;
-- line 545
CREATE USER dbine_test_sched_ql IDENTIFIED BY 'Pw_sched_ql1';
             GRANT SELECT ON *.* TO dbine_test_sched_ql;
             GRANT SELECT ON system.query_log TO dbine_test_sched_ql;
-- line 676
CREATE STREAM default.dbine_test_sched_out (n uint64);

-- source: crates/drivers/clickhouse/tests/search.rs
-- line 89
CREATE TABLE ventas (id UInt64, total Float64) ENGINE = MergeTree ORDER BY id;
-- line 92
CREATE TABLE ventas_hist (id UInt64, nota String DEFAULT '100%_x') ENGINE = MergeTree ORDER BY id;
-- line 95
CREATE VIEW v_ventas AS
SELECT id, total
FROM ventas;
-- line 98
CREATE MATERIALIZED VIEW mv_ventas ENGINE = MergeTree ORDER BY id AS SELECT id, sum(total) AS t FROM ventas GROUP BY id;
-- line 101
CREATE DICTIONARY d_ventas (id UInt64, total Float64) PRIMARY KEY id SOURCE(CLICKHOUSE(TABLE 'ventas' DB 'dbine_search')) LAYOUT(FLAT()) LIFETIME(0);
-- line 107
CREATE FUNCTION dbine_search_total AS (ventas) -> ventas * 100;

-- source: crates/drivers/clickhouse/tests/security.rs
-- line 48
CREATE TABLE dbine_sec.facturas (id Int32, total Decimal(10, 2)) ENGINE = MergeTree ORDER BY id;
-- line 327
ALTER VIEW MODIFY QUERY;

-- source: crates/drivers/clickhouse/tests/sort.rs
-- line 123
CREATE DATABASE IF NOT EXISTS dbine_sort;
-- line 125
CREATE TABLE dbine_sort.t (id Int32, `Grupo Mixto` String, `Valor` Int32, `a\`b\\` Int32 DEFAULT -id) ENGINE = MergeTree ORDER BY id;
-- line 126
INSERT INTO dbine_sort.t (id, `Grupo Mixto`, `Valor`) VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/clickhouse/tests/stats.rs
-- line 46
CREATE TABLE dbine_stats.ventas (id UInt64) ENGINE = MergeTree ORDER BY id;
-- line 51
INSERT INTO dbine_stats.ventas SELECT number FROM numbers(1234);
-- line 56
CREATE TABLE dbine_stats.bitacora (id UInt64) ENGINE = Log;
-- line 61
CREATE VIEW dbine_stats.v AS SELECT id FROM dbine_stats.ventas COMMENT 'ventas por id';
-- line 66
CREATE MATERIALIZED VIEW dbine_stats.mv ENGINE = MergeTree ORDER BY id AS SELECT id FROM dbine_stats.ventas COMMENT 'copia';
-- line 115
CREATE STREAM dbine_stats_s (a int64);
-- line 116
INSERT INTO dbine_stats_s (a) VALUES (1), (2), (3);

-- source: crates/drivers/clickhouse/tests/transfer.rs
-- line 139
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 143
CREATE TABLE FMT_t (
    id UInt32, i8 Nullable(Int8), i64 Int64, u64 UInt64, i128 Int128, u256 UInt256, f32 Float32, f64 Nullable(Float64),
    b Bool, d32 Decimal(9, 4), d256 Nullable(Decimal(76, 20)), s Nullable(String), bin String, fs FixedString(4),
    lc LowCardinality(Nullable(String)), dt Date, d32e Date32, ts DateTime, ts_mad DateTime('Europe/Madrid'),
    ts64 Nullable(DateTime64(6, 'UTC')), u UUID, ip4 IPv4, ip6 IPv6, e Enum8('a''b' = 1, 'z' = -3),
    arr Array(Nullable(Int32)), m Map(String, Array(UInt8)), t Tuple(p UInt8, q String), j JSON, pt Point
) ENGINE = MergeTree ORDER BY id;
-- line 147
INSERT INTO src VALUES
        (1, -128, -9223372036854775808, 18446744073709551615, -170141183460469231731687303715884105728,
         115792089237316195423570985008687907853269984665640564039457584007913129639935, 1.5, 1e300,
         true, -12345.6789, 12345678901234567890123456789012345678901234567890.12345678901234567890,
         'héllo ''quoted''', unhex('FF00FE'), 'ab', 'low', '2149-06-06', '1900-01-01', '2024-02-29 23:59:59',
         '2024-07-01 10:00:00', '2024-01-01 00:00:00.123456', '61f0c404-5cb3-11e7-907b-a6006ad3dba0',
         '116.106.34.242', '2001:db8::ff00:42:8329', 'a''b', [1, NULL, 3], {'k': [1, 2]}, (7, 'x'),
         '{"a": 1, "b": {"c": [1, 2]}}', (1.5, -2.5)),
        (2, NULL, 0, 0, 0, 0, 0, NULL, false, 0, NULL, NULL, '', '', NULL, '1970-01-01', '1970-01-01',
         '1970-01-01 00:00:00', '2024-01-01 00:00:00', NULL, '00000000-0000-0000-0000-000000000000', '0.0.0.0', '::',
         'z', [], {}, (0, ''), '{}', (0, 0));
-- line 257
CREATE TABLE other (id UInt64) ENGINE = MergeTree ORDER BY id;
-- line 344
CREATE VIEW failing AS SELECT number, throwIf(number = 300000) AS x FROM numbers(1000000);
-- line 360
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 366
CREATE TABLE FMT_t (id UInt64, name String, amount Decimal(18, 4), ratio Float64, created DateTime64(3), flag Bool,
                note Nullable(String), code LowCardinality(String), uid UUID) ENGINE = MergeTree ORDER BY id;
-- line 370
INSERT INTO bench_src SELECT number, concat('name-', toString(number)), number / 7, number * 0.37,
         toDateTime64('2020-01-01 00:00:00', 3) + number, number % 2 = 0,
         if(number % 5 = 0, NULL, repeat('x', number % 40)), ['a', 'b', 'c'][number % 3 + 1], generateUUIDv4()
         FROM numbers(1000000);
-- line 457
CREATE STREAM FMT_t (id int32, name nullable(string), amount decimal(10, 2), at datetime64(3), tags array(string));
-- line 459
INSERT INTO tp_src (id, name, amount, at, tags) SELECT number, if(number % 3 = 0, NULL, to_string(number)), number / 4, to_datetime64('2024-01-01 00:00:00', 3) + number, ['a', 'b'] FROM numbers(5000);
-- line 574
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 579
CREATE TABLE cancel_dst (id UInt32, name String) ENGINE = MergeTree ORDER BY id;
-- line 629
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 639
CREATE TABLE nn (id UInt8, d DateTime('Asia/Tokyo'), j JSON) ENGINE = MergeTree ORDER BY id;
-- line 670
CREATE TABLE nested_tz (id UInt8, a Array(DateTime('Asia/Tokyo')), m Map(String, DateTime64(3, 'Asia/Tokyo')), t Tuple(x UInt8, y Array(Nullable(DateTime('Asia/Tokyo'))))) ENGINE = MergeTree ORDER BY id;
-- line 740
CREATE TABLE `we\\ird` (`a\\` UInt8, `x\\\`) SELECT * FROM system.one` String) ENGINE = MergeTree ORDER BY tuple();
-- line 784
CREATE TABLE maps (id UInt8, m Map(String, UInt8)) ENGINE = MergeTree ORDER BY id;
-- line 789
INSERT INTO maps VALUES (1, map('b', 1, 'a', 2, 'b', 3));
-- line 813
CREATE TABLE nested_bin (id UInt8, a Array(String)) ENGINE = MergeTree ORDER BY id;
-- line 818
INSERT INTO nested_bin VALUES (1, [unhex('FF00FE')]);
-- line 836
CREATE TABLE many (id UInt64, s String) ENGINE = MergeTree ORDER BY id;
-- line 841
INSERT INTO many SELECT number, repeat('x', 20) FROM numbers(100000);
-- line 845
CREATE TABLE many_dst AS many;
-- line 893
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 904
CREATE TABLE ntz (id UInt8, d Nullable(DateTime('Asia/Tokyo')), e Nullable(DateTime64(3, 'Asia/Tokyo'))) ENGINE = MergeTree ORDER BY id;
-- line 905
CREATE TABLE ntz_dst AS ntz;
-- line 906
INSERT INTO ntz VALUES (1, NULL, '2024-01-01 00:00:00.250'), (2, '2024-01-01 00:00:00', NULL), (3, NULL, NULL);
-- line 958
CREATE TABLE FMT_name (id UInt8, d FMT_ty) ENGINE = MergeTree ORDER BY id SETTINGS allow_experimental_dynamic_type = 1, allow_experimental_variant_type = 1;
-- line 959
CREATE TABLE FMT_name_dst AS FMT_name;
-- line 962
INSERT INTO FMT_name VALUES (1, NULL), (2, 42), (3, 'x');
-- line 1018
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 1036
CREATE TABLE FMT_name (id UInt8, d FMT_ty) ENGINE = MergeTree ORDER BY id;
-- line 1094
CREATE TABLE c_var (id UInt8, t Tuple(`a(` Variant(String, UInt64))) ENGINE = MergeTree ORDER BY id SETTINGS allow_experimental_variant_type = 1;
-- line 1097
INSERT INTO c_var VALUES (1, tuple(NULL)), (2, tuple(42::UInt64));
-- line 1118
CREATE TABLE cancel3 (id UInt32, name String) ENGINE = MergeTree ORDER BY id;
-- line 1173
CREATE DATABASE IF NOT EXISTS dbine_transfer;
-- line 1227
CREATE TABLE FMT_name (id UInt8, d FMT_ty) ENGINE = MergeTree ORDER BY id;

-- source: crates/drivers/clickhouse/tests/vector_search.rs
-- line 233
CREATE DATABASE dbine_e2e_vsearch;
-- line 249
CREATE TABLE dbine_e2e_vsearch.items (id Int32, cat String, v Array(Float32)FMT_bf16, d Array(Float64)FMT_index) ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 1;
-- line 271
INSERT INTO dbine_e2e_vsearch.items (id, cat, v, d) VALUES (1, 'a', [1,0,0], [1,0,0]), (2, 'b', [0,1,0], [0,1,0]), (3, 'a', [0.9,0.1,0], [0.9,0.1,0]);
-- line 309
CREATE TABLE dbine_e2e_vsearch.dp (id Int32, cat String, v Array(Float32), INDEX ix_dp v TYPE vector_similarity('hnsw', 'dotProduct', 3) GRANULARITY 100000000) ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 1;
-- line 315
INSERT INTO dbine_e2e_vsearch.dp (id, cat, v) VALUES (1, 'a', [1,0,0]), (2, 'b', [0,1,0]), (3, 'a', [0.9,0.1,0]);
-- line 364
CREATE STREAM FMT_stream (id int32, cat string, v array(float32));
-- line 369
INSERT INTO FMT_stream (id, cat, v) VALUES (1, 'a', [1,0,0]), (2, 'b', [0,1,0]), (3, 'a', [0.9,0.1,0]);

-- source: crates/drivers/clickhouse/tests/vector_versions.rs
-- line 132
CREATE DATABASE `FMT_db`;
-- line 321
CREATE DATABASE `FMT_db`;

-- source: crates/drivers/clickhouse/tests/vectors.rs
-- line 217
CREATE DATABASE FMT_pg_db;
-- line 218
CREATE EXTENSION vector;
-- line 226
CREATE DATABASE `FMT_db`;
-- line 463
ALTER TABLE `FMT_db`.t DROP INDEX ip_ix;
-- line 576
CREATE TABLE v (id int PRIMARY KEY, emb vector(3)); INSERT INTO v VALUES (1, '[0.25,-1,3]'), (2, '[1e-7,0,1]');
-- line 591
CREATE TABLE `FMT_db`.p (id UInt64, emb Array(Float32), INDEX pe emb TYPE vector_similarity('hnsw', 'L2Distance', 3)) ENGINE = MergeTree ORDER BY id;


-- source: valid SQL the parser doesn't read (review of the syntax check)
WITH 1 AS x SELECT x;
SELECT * FROM t WHERE a GLOBAL IN (SELECT a FROM u);
SELECT * FROM t ASOF JOIN u ON t.id = u.id AND t.ts >= u.ts;
SELECT * FROM t JOIN u USING id;
SELECT * FROM t FINAL;
SELECT * FROM t SAMPLE 0.1;
SELECT * FROM t PREWHERE a = 1;
SELECT a FROM t LIMIT 1 BY a;
SELECT a, x FROM t ARRAY JOIN arr AS x;
SELECT a FROM t SETTINGS max_threads = 1;
SELECT a FROM t FORMAT JSONEachRow;
SELECT a, count() FROM t GROUP BY a WITH TOTALS;
SELECT * FROM t ANY LEFT JOIN u USING (id);
SELECT a FROM t ORDER BY a WITH FILL;
SELECT arrayMap(x -> x * 2, [1, 2]);
SELECT * EXCEPT (a) FROM t;
SELECT COLUMNS('^a') FROM t;
SELECT a::String FROM t;
SELECT {p:UInt32};
SELECT tuple(1, 2).1;
SELECT * FROM numbers(10);
SELECT a FROM t INTO OUTFILE 'x.csv';
