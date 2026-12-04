-- source: crates/drivers/duckdb/tests/compare.rs
-- line 62
CREATE SCHEMA ventas;
CREATE TYPE estado AS ENUM ('nuevo', 'pagado', 'it''s');
CREATE TYPE ventas.punto AS STRUCT(x INTEGER, y VARCHAR);
CREATE TYPE importe AS DECIMAL(18,2);
CREATE SEQUENCE ventas.folio START WITH 100 INCREMENT BY 5 MAXVALUE 100000 CYCLE;
CREATE TABLE ventas.pedidos (
    id INTEGER PRIMARY KEY,
    cliente VARCHAR NOT NULL CHECK (length(cliente) > 1),
    total DECIMAL(18,2),
    estado ENUM('nuevo', 'pagado', 'it''s'),
    CHECK (total >= 0 AND total < 1000000)
);
CREATE INDEX ix_cliente ON ventas.pedidos (lower(cliente), id);
CREATE INDEX ix_mas ON ventas.pedidos ((id + 1));
CREATE UNIQUE INDEX ux_cliente ON ventas.pedidos (cliente);
CREATE VIEW ventas.v_pedidos AS SELECT id, cliente FROM ventas.pedidos;
-- line 81
CREATE SCHEMA ventas;
CREATE TYPE estado AS ENUM ('nuevo', 'pagado');
CREATE TYPE sobra AS INTEGER[];
CREATE SEQUENCE ventas.folio START WITH 1;
CREATE SEQUENCE ventas.extra;
CREATE TABLE ventas.pedidos (
    id INTEGER PRIMARY KEY,
    cliente VARCHAR NOT NULL,
    total DECIMAL(18,2),
    estado ENUM('nuevo', 'pagado', 'it''s'),
    CHECK (total >= 0)
);
INSERT INTO ventas.pedidos VALUES (1, 'uno', 10, 'nuevo');
CREATE INDEX ix_cliente ON ventas.pedidos (cliente);
-- line 147
CREATE TYPE "main"."estado" AS ENUM('nuevo', 'pagado', 'it''s');
-- line 151
CREATE TYPE "ventas"."punto" AS STRUCT(x INTEGER, y VARCHAR);
-- line 155
CREATE TYPE "main"."importe" AS DECIMAL(18,2);

-- source: crates/drivers/duckdb/tests/functions.rs
-- line 17
CREATE SCHEMA dbine_fn;
         CREATE MACRO dbine_fn.twice(a) AS a * 2;
         CREATE MACRO dbine_fn.upto(n) AS TABLE SELECT * FROM range(n);

-- source: crates/drivers/duckdb/tests/index_usage.rs
-- line 34
CREATE TABLE ixu_p (id INTEGER PRIMARY KEY);
         CREATE TABLE ixu_t (id INTEGER PRIMARY KEY, p_id INTEGER REFERENCES ixu_p(id), a INTEGER, b INTEGER);
         CREATE INDEX ixu_a ON ixu_t (a);
         CREATE INDEX ixu_b ON ixu_t (b);
         INSERT INTO ixu_p VALUES (1);
         INSERT INTO ixu_t SELECT i, 1, i, i * 2 FROM range(1, 201) r(i);

-- source: crates/drivers/duckdb/tests/integration.rs
-- line 35
CREATE TABLE t (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL DEFAULT 'x');
             INSERT INTO t SELECT i, 'n' || i FROM range(10) r(i);
             CREATE VIEW v AS SELECT id FROM t;
             CREATE MACRO twice(a) AS a * 2;
             CREATE SEQUENCE seq;
-- line 104
SELECT count(*) FROM range(10000000000) a;
-- line 118
SELECT count(*) FROM t;
-- line 143
ATTACH ':memory:' AS other; CREATE TABLE other.main.x (a INT);
-- line 156
USE other;
-- line 159
USE other.main; SELECT current_database();
-- line 176
USE memory;
-- line 192
CREATE TABLE a AS SELECT range id, range % 10 g FROM range(20000);
         CREATE TABLE b AS SELECT range id, range % 1000 a_id FROM range(5000);
-- line 204
SELECT a.g, count(*) FROM a JOIN b ON b.a_id = a.id GROUP BY a.g; DELETE FROM b WHERE id < 100; CREATE TABLE c (x INT);
-- line 220
SELECT count(*) FROM b;
-- line 228
SELECT count(*) FROM a WHERE g = 3; DELETE FROM b WHERE id < 100; SELECT sum(id) FROM b;
-- line 269
CREATE SEQUENCE seq_c;
         CREATE TABLE clientes (id INTEGER DEFAULT nextval('seq_c') PRIMARY KEY, email VARCHAR NOT NULL UNIQUE, nombre VARCHAR);
         CREATE TABLE pedidos (id INTEGER PRIMARY KEY, cliente_id INTEGER REFERENCES clientes(id), total DECIMAL(10,2) DEFAULT 0, tags VARCHAR[]);
         CREATE TABLE lineas (pedido_id INTEGER, n INTEGER, producto VARCHAR, PRIMARY KEY (pedido_id, n), FOREIGN KEY (pedido_id) REFERENCES pedidos(id));
         CREATE INDEX ix_nombre ON clientes(nombre);
         COMMENT ON TABLE clientes IS 'Clientes';
         COMMENT ON COLUMN clientes.nombre IS 'Nombre y apellido';
-- line 422
CREATE TABLE big AS SELECT range AS i, md5(range::VARCHAR) AS h FROM range(200000); CHECKPOINT;
-- line 467
COPY (SELECT range AS id, range * 1.5 AS total FROM range(5)) TO 'FMT_x' (FORMAT PARQUET);
-- line 507
SELECT c.nombre, e.tipo FROM clientes c JOIN eventos e USING (id) ORDER BY 1;
         SELECT SUM(total) FROM ventas;
         SELECT * FROM "2024/tabulado";
         SELECT COUNT(*) FROM 'clientes.csv';
-- line 550
SELECT COUNT(*) FROM clientes;
-- line 584
CREATE TABLE sync_padre (id INTEGER PRIMARY KEY, codigo INTEGER);
         CREATE TABLE sync_hijo (id INTEGER PRIMARY KEY, padre_id INTEGER REFERENCES sync_padre (id), nombre VARCHAR NOT NULL, codigo INTEGER, baja DATE);
         CREATE INDEX ix_sync_hijo_nombre ON sync_hijo (nombre);
         INSERT INTO sync_padre VALUES (1, 10), (5, 50);
         INSERT INTO sync_hijo VALUES (1, 1, 'uno', 5, NULL);
-- line 697
SELECT count(*) FROM sync_hijo WHERE codigo = 5;
-- line 746
SELECT schema_name FROM duckdb_schemas() WHERE schema_name = 'Ventas "2"';
-- line 771
CREATE TABLE "Ventas ""2""".t (x INT);
-- line 798
SELECT schema_name FROM duckdb_schemas() WHERE schema_name = 'Ventas "2"';
-- line 835
ATTACH 'FMT_x' AS dbine_other;
-- line 839
SELECT database_name FROM duckdb_schemas() WHERE schema_name = 'Esq 2' ORDER BY 1;
-- line 882
DETACH dbine_other;

-- source: crates/drivers/duckdb/tests/objects_page.rs
-- line 184
CREATE TABLE t_FMT_i (id INTEGER);
-- line 187
CREATE TABLE "FMT_t" (id INTEGER);
-- line 189
CREATE VIEW v_FMT_i AS SELECT 1 AS x;
-- line 192
CREATE SCHEMA s2;
-- line 193
CREATE SCHEMA "Ünï";
-- line 194
CREATE TABLE s2.orders (id INTEGER);
-- line 195
CREATE TABLE s2."élan" (id INTEGER);
-- line 196
CREATE VIEW "Ünï".v_x AS SELECT 1 AS x;
-- line 197
CREATE MACRO f_10(a) AS a, (a, b) AS a + b;
-- line 198
CREATE MACRO s2.f_b(a) AS a * 2;
-- line 199
CREATE MACRO main.tm() AS TABLE SELECT 1 AS x;
-- line 201
CREATE SEQUENCE dup;
-- line 202
CREATE MACRO dup() AS 1;
-- line 203
CREATE TYPE dup AS ENUM ('a', 'b');
-- line 204
CREATE SEQUENCE s2.seq_a;
-- line 205
CREATE TYPE s2.mood AS ENUM ('x');
-- line 243
CREATE TABLE scratch (id INTEGER);
-- line 244
CREATE MACRO twice(a) AS a * 2;

-- source: crates/drivers/duckdb/tests/properties.rs
-- line 20
CREATE TABLE t AS SELECT range AS i FROM range(1000); CHECKPOINT;

-- source: crates/drivers/duckdb/tests/rename.rs
-- line 129
CREATE TABLE t (id INTEGER PRIMARY KEY, pepe VARCHAR CHECK (pepe <> ''));
         CREATE TABLE t2 (id INTEGER, tid INTEGER REFERENCES t (id));
         CREATE TABLE t3 (pepe VARCHAR);
         CREATE INDEX ix_pepe ON t (pepe);
         CREATE VIEW v AS SELECT id, pepe FROM t;
         CREATE MACRO m() AS TABLE SELECT pepe FROM t WHERE pepe IS NOT NULL;
         CREATE MACRO dyn() AS TABLE SELECT * FROM query('SELECT pepe FROM t');
         CREATE MACRO other() AS TABLE SELECT pepe FROM t3;
         INSERT INTO t VALUES (1, 'a');
         INSERT INTO t3 VALUES ('z');
-- line 204
CREATE VIEW w AS SELECT pepe FROM v;

-- source: crates/drivers/duckdb/tests/script.rs
-- line 43
CREATE TABLE tag (id INTEGER PRIMARY KEY, label VARCHAR UNIQUE, note VARCHAR);
         CREATE UNIQUE INDEX tag_note ON tag (note);
         CREATE TABLE person_tag (person INTEGER, label VARCHAR REFERENCES tag (label));
-- line 72
INSERT INTO tag VALUES (1, 'a', NULL); INSERT INTO person_tag VALUES (7, 'a');
-- line 120
CREATE TABLE t (id INTEGER, m MAP(VARCHAR, INTEGER), mi MAP(INTEGER, VARCHAR),
                         st STRUCT(a INTEGER, b VARCHAR), ts TIMESTAMP, tz TIMESTAMPTZ, d DATE);
         INSERT INTO t VALUES
           (1, MAP {'k': 1, 'x''y': 2}, MAP {1: 'a'}, {'a': 1, 'b': 'x''y'}, 'infinity', '-infinity', 'infinity'),
           (2, NULL, NULL, NULL, '-infinity', 'infinity', '-infinity'),
           (3, MAP {}, MAP {}, {'a': NULL, 'b': NULL}, '2024-01-02 03:04:05', '2024-01-02 03:04:05+00', '2024-01-02');

-- source: crates/drivers/duckdb/tests/sort.rs
-- line 106
CREATE TABLE main.dbine_sort (id INTEGER PRIMARY KEY, "Grupo Mixto" VARCHAR, "Valor" INTEGER);
-- line 107
INSERT INTO main.dbine_sort VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/duckdb/tests/stats.rs
-- line 19
CREATE TABLE t AS SELECT range AS i FROM range(1000);
         CREATE TABLE empty_t (a INT);
         CREATE VIEW v AS SELECT * FROM t;
         CREATE MACRO twice(x) AS x * 2;
         CREATE SEQUENCE seq;
         CREATE TYPE mood AS ENUM ('ok', 'bad');
         COMMENT ON VIEW v IS 'Vista de t';
         COMMENT ON MACRO twice IS 'El doble';
         COMMENT ON SEQUENCE seq IS 'Ids';
         COMMENT ON TYPE mood IS 'Ánimo';
         CHECKPOINT;

-- source: crates/drivers/duckdb/tests/transfer.rs
-- line 126
CREATE TYPE mood AS ENUM ('ok', 'sad');
CREATE TABLE t (
    id INTEGER NOT NULL, b BOOLEAN, ti TINYINT, ub UBIGINT, h HUGEINT, uh UHUGEINT, f FLOAT, d DOUBLE,
    dec DECIMAL(38,10), dsmall DECIMAL(5,2), s VARCHAR, bl BLOB, dt DATE, tm TIME, ts TIMESTAMP, tsns TIMESTAMP_NS,
    tz TIMESTAMPTZ, u UUID, j JSON, l INTEGER[], st STRUCT(a INTEGER, b VARCHAR), m MAP(VARCHAR, INTEGER),
    iv INTERVAL, e mood, arr DOUBLE[2]
);
-- line 134
INSERT INTO t VALUES (
    1, true, -128, 18446744073709551615, -170141183460469231731687303715884105728, 340282366920938463463374607431768211455,
    1.5, -2.25e300, 1234567890123456789012345678.0123456789, -999.99, 'ñandú ''q''', '\x00\xFF'::BLOB,
    DATE '2024-02-29', TIME '13:45:00.123456', TIMESTAMP '2024-01-31 13:45:00.5', TIMESTAMP_NS '2024-01-31 13:45:00.123456789',
    TIMESTAMPTZ '2024-01-31 13:45:00.25+02:00', '123e4567-e89b-12d3-a456-426614174000', '{"k": [1, 2]}', [1, NULL, 3],
    {'a': 7, 'b': 'x'}, MAP {'k': 1}, INTERVAL '1 month 2 days 3 seconds', 'sad', [1.5, 2.5]
);
-- line 148
INSERT INTO t (id) VALUES (2);
-- line 208
INSERT INTO t (id) VALUES (2);
-- line 277
INSERT INTO t (id) VALUES (11);
-- line 330
CREATE TABLE t2 AS SELECT * FROM t LIMIT 0;
-- line 393
CREATE TABLE big (id BIGINT, a BIGINT, f DOUBLE, s VARCHAR, dec DECIMAL(18,2), ts TIMESTAMP);
-- line 400
CREATE TABLE big (id BIGINT, a BIGINT, f DOUBLE, s VARCHAR, dec DECIMAL(18,2), ts TIMESTAMP); FMT_x;
-- line 491
CREATE TABLE t (id BIGINT, s VARCHAR);
-- line 514
INSERT INTO t VALUES (-1, 'x');
-- line 535
CREATE TABLE src AS SELECT range AS id, 'row ' || range AS s FROM range(3000000);
-- line 538
CREATE TABLE dst AS SELECT * FROM src LIMIT 0;
-- line 547
CREATE VIEW huge AS SELECT range AS id, 'x' AS s FROM range(1000000000000);
-- line 572
INSERT INTO dst VALUES (1, 'a');
-- line 600
CREATE SEQUENCE sq; CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1), (2), (3); CREATE TABLE t2 (id INTEGER);
-- line 659
CREATE TABLE n (
    id INTEGER, d38 DECIMAL(38,10)[], d18 DECIMAL(18,3)[], sd STRUCT(d DECIMAL(38,10)), bl BLOB[], sb STRUCT(b BLOB),
    mk MAP(VARCHAR[], INTEGER), vi VARINT[], hu HUGEINT[], un UNION(n DECIMAL(38,10), s VARCHAR), tz TIMESTAMPTZ[],
    mb MAP(INTEGER, BLOB), fx DECIMAL(5,2)[2], nm STRUCT("my f" INTEGER, "q""x" VARCHAR[]), en ENUM('a,b', 'c''d')[],
    js JSON[], iv INTERVAL[], sl STRUCT(l DECIMAL(10,2)[], u UUID)[], ms MAP(VARCHAR, STRUCT(b BLOB))
);
-- line 666
INSERT INTO n VALUES (
    1, [1234567890123456789012345678.0123456789], [123456789012345.678], {'d': 1234567890123456789012345678.0123456789},
    ['\x00\xFF'::BLOB, 'a\x5Cb'::BLOB], {'b': '\x00'::BLOB}, MAP {['x']: 1, ['y,z', 'q''r']: 2},
    [123456789012345678901234567890123456789012345678901234567890::VARINT], ['-170141183460469231731687303715884105728'::HUGEINT],
    union_value(n := 12345678901234567890.0123456789::DECIMAL(38,10)),
    ['1850-01-01 00:00:00+00'::TIMESTAMPTZ, '-0043-03-15 00:00:00+00'::TIMESTAMPTZ, '2024-01-31 13:45:00.25+02'::TIMESTAMPTZ, 'infinity'::TIMESTAMPTZ],
    MAP {1: '\x00\x01'::BLOB}, [1.5, -999.99], {'my f': 7, 'q"x': ['a', NULL]}, ['a,b', 'c''d'],
    ['{"k":[1,2]}'::JSON, NULL], [INTERVAL '1 month 2 days 3 seconds'], [{'l': [0.01, NULL], 'u': '123e4567-e89b-12d3-a456-426614174000'}],
    MAP {'k': {'b': '\xDE\xAD'::BLOB}}
), (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
(3, [NULL], [], {'d': NULL}, [NULL], {'b': NULL}, MAP {}, [], [NULL], union_value(s := 'x'), [NULL], MAP {}, NULL,
    {'my f': NULL, 'q"x': NULL}, [], [], [], [NULL], MAP {'k': NULL});
-- line 775
CREATE TABLE f (id INTEGER, d DOUBLE[], r FLOAT[], s STRUCT(d DOUBLE, f FLOAT), m MAP(VARCHAR, DOUBLE), j STRUCT(j JSON), l JSON[]);
-- line 779
INSERT INTO f VALUES
        (1, ['nan'::DOUBLE, 'inf', '-inf', -0.0, 5e-324, 1.7976931348623157e308, NULL], ['nan'::FLOAT, 'inf', '-inf', 3.4028235e38, 0.1],
            {'d': 'nan', 'f': '-inf'}, MAP {'a': 'inf'::DOUBLE, 'b': 1.5},
            {'j': '{"a":1.00000000000000000001,"b":12345678901234567890123}'}, ['{"x":0.10000000000000000001}', '[1e400]', NULL]),
        (2, NULL, NULL, NULL, NULL, NULL, NULL);
-- line 869
CREATE TABLE k (id INTEGER, m MAP(DOUBLE, DOUBLE), f MAP(FLOAT, INTEGER)[], j STRUCT(j JSON), l JSON[]);
-- line 873
INSERT INTO k VALUES (1, MAP {'nan'::DOUBLE: '-inf'::DOUBLE, -0.0: 0.1, 'inf': 'nan', 5e-324: 1}, [MAP {'-inf'::FLOAT: 1, 0.1: 2}], NULL, NULL);
-- line 937
CREATE TABLE z (id INTEGER, x TIMESTAMPTZ);
-- line 941
INSERT INTO z VALUES (1, '294246-12-31 23:59:59.999999+00'), (2, '12000-01-01 00:00:00+00'), (3, '-0043-03-15 00:00:00+00'),
         (4, '1850-01-01 00:00:00+00'), (5, 'infinity'), (6, '-infinity'), (7, '290309-12-22 (BC) 00:00:00+00'),
         (8, '2024-01-31 13:45:00.25+02'), (9, NULL);
-- line 987
CREATE TABLE m ("Mixed" INTEGER, other VARCHAR, l INTEGER[]);
-- line 990
INSERT INTO m VALUES (1, 'a', [1]);
-- line 1059
CREATE TABLE t (id BIGINT, s VARCHAR);

-- source: crates/drivers/duckdb/tests/vector_search.rs
-- line 214
CREATE TABLE main.items (id INTEGER, cat VARCHAR, v FLOAT[3], d DOUBLE[3]);
-- line 219
INSERT INTO main.items VALUES (1, 'a', [1,0,0], [1,0,0]), (2, 'b', [0,1,0], [0,1,0]), (3, 'a', [0.9,0.1,0], [0.9,0.1,0]);
-- line 240
CREATE INDEX items_v ON main.items USING HNSW (v) WITH (metric = 'cosine');

-- source: crates/drivers/duckdb/tests/vectors.rs
-- line 217
CREATE DATABASE FMT_pg_db;
-- line 218
CREATE EXTENSION vector;
-- line 327
CREATE INDEX t_bare ON t USING HNSW (emb);
-- line 412
CREATE TABLE v (id int PRIMARY KEY, emb vector(3)); INSERT INTO v VALUES (1, '[0.25,-1,3]'), (2, '[1e-7,0,1]');
-- line 426
CREATE TABLE p (id INTEGER PRIMARY KEY, emb FLOAT[3]);
-- line 455
INSERT INTO t VALUES (4, [0, 0, 1], [1, 1]);


-- source: valid SQL the parser doesn't read (review of the syntax check)
SELECT * FROM t ASOF JOIN u USING (id, ts);
SELECT * FROM t USING SAMPLE 10%;
SELECT * EXCLUDE (a) FROM t;
SELECT * REPLACE (a + 1 AS a) FROM t;
SELECT COLUMNS('a.*') FROM t;
SELECT a, count(*) FROM t GROUP BY ALL ORDER BY ALL;
SELECT * FROM t POSITIONAL JOIN u;
SELECT * FROM t QUALIFY row_number() OVER () = 1;
SELECT list_transform([1, 2], x -> x + 1);
SELECT {'a': 1}, [1, 2][1], MAP {'a': 1};
SELECT * FROM 'file.parquet';
SELECT * FROM read_csv('x.csv', header = true);
SELECT a::INTEGER[] FROM t;
SELECT * FROM t LIMIT 10%;
SELECT * FROM t TABLESAMPLE 10%;
SELECT * FROM t ANTI JOIN u USING (id);
SELECT * FROM t SEMI JOIN u USING (id);
SELECT 1 AS a UNION BY NAME SELECT 2 AS a;
SELECT #1 FROM t;
INSERT OR REPLACE INTO t VALUES (1);
INSERT INTO t BY NAME SELECT 1 AS a;
SELECT * FROM range(10) t (i);
SELECT a // 2, a ** 2 FROM t;
SELECT * FROM t USING SAMPLE reservoir(10 ROWS) REPEATABLE (1);
