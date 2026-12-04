-- source: crates/drivers/sqlite/tests/compare.rs
-- line 56
CREATE TABLE docs (
    id INTEGER PRIMARY KEY,
    titulo TEXT NOT NULL CHECK (length(titulo) > 0),
    n INT CONSTRAINT ck_n CHECK (n >= 0),
    CONSTRAINT ck_t CHECK (n < 1000 OR titulo <> '')
);
CREATE INDEX ix_titulo ON docs (titulo COLLATE NOCASE DESC, n);
CREATE INDEX ix_lower ON docs (lower(titulo)) WHERE n > 0;
CREATE VIRTUAL TABLE docs_fts USING fts5(titulo, cuerpo, tokenize = 'porter');
CREATE VIRTUAL TABLE otro_fts USING fts4(a);
CREATE VIEW v_docs AS SELECT id, titulo FROM docs;
-- line 70
CREATE TABLE docs (
    id INTEGER PRIMARY KEY,
    titulo TEXT NOT NULL,
    n INT CONSTRAINT ck_n CHECK (n >= 10)
);
INSERT INTO docs VALUES (1, 'uno', 20);
CREATE INDEX ix_titulo ON docs (titulo, n);
CREATE VIRTUAL TABLE docs_fts USING fts5(titulo);
CREATE VIRTUAL TABLE sobra_fts USING fts5(x);
-- line 120
CREATE VIRTUAL TABLE docs_fts USING fts5(titulo, cuerpo, tokenize = 'porter');
-- line 256
CREATE TABLE padre (id INTEGER PRIMARY KEY, nombre TEXT);
CREATE TABLE otro (cod TEXT PRIMARY KEY);
CREATE TABLE hijo (
    id INTEGER PRIMARY KEY,
    padre_id INT REFERENCES padre (id),
    cod TEXT,
    x INT CONSTRAINT ck_x CHECK (x > 0),
    extra TEXT,
    CONSTRAINT fk_otro FOREIGN KEY (cod) REFERENCES otro (cod)
);
CREATE INDEX ix_x ON hijo (x);
CREATE INDEX ix_cod ON hijo (cod);
CREATE VIEW v_hijo AS SELECT id, x FROM hijo;
CREATE TRIGGER tg_padre AFTER INSERT ON padre BEGIN UPDATE padre SET nombre = upper(nombre) WHERE id = NEW.id; END;
INSERT INTO padre VALUES (1, 'uno');
INSERT INTO otro VALUES ('a');
INSERT INTO hijo VALUES (1, 1, 'a', 5, 'e');

-- source: crates/drivers/sqlite/tests/index_usage.rs
-- line 29
CREATE TABLE ixu_p (id INTEGER PRIMARY KEY);
         CREATE TABLE ixu_t (id INTEGER PRIMARY KEY, p_id INTEGER REFERENCES ixu_p(id), a INTEGER, b INTEGER);
         CREATE INDEX ixu_a ON ixu_t (a);
         CREATE INDEX ixu_b ON ixu_t (b);
         INSERT INTO ixu_p VALUES (1);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
         INSERT INTO ixu_t SELECT i, 1, i, i * 2 FROM n;

-- source: crates/drivers/sqlite/tests/integration.rs
-- line 36
CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'x');
         CREATE VIEW v AS SELECT * FROM t;
         CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END;
         INSERT INTO t (name) VALUES ('a'), ('b'), ('c');
-- line 75
SELECT * FROM t;
-- line 114
INSERT INTO t (name) VALUES ('manual');
-- line 121
BEGIN; DELETE FROM t WHERE name = 'manual'; COMMIT;
-- line 134
SELECT min(id) FROM t;
-- line 168
CREATE TABLE a (id INTEGER PRIMARY KEY, g INT); CREATE TABLE b (id INTEGER PRIMARY KEY, a_id INT);
         INSERT INTO a VALUES (1, 1), (2, 2); INSERT INTO b VALUES (1, 1), (2, 2), (3, 2);
-- line 179
SELECT * FROM a JOIN b ON b.a_id = a.id ORDER BY a.g; DELETE FROM b; CREATE TABLE c (x);
-- line 192
SELECT count(*) FROM b;
-- line 200
DELETE FROM b WHERE id = 1; SELECT count(*) FROM b;
-- line 227
CREATE TABLE a (id INTEGER PRIMARY KEY AUTOINCREMENT, n TEXT NOT NULL, ok BOOLEAN);
         CREATE TABLE b (id INTEGER PRIMARY KEY, a_id INTEGER REFERENCES a (id) ON DELETE CASCADE);
         CREATE INDEX b_a ON b (a_id);
-- line 262
SELECT n, ok FROM a ORDER BY id;
-- line 281
PRAGMA journal_mode = WAL;
         CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
         INSERT INTO t (v) SELECT hex(randomblob(50)) FROM n;
         SELECT COUNT(*) FROM t;
-- line 331
CREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT); INSERT INTO t (n) VALUES ('a'), ('b'), ('c');
-- line 334
SELECT id, n FROM t ORDER BY id;
-- line 349
INSERT INTO t (n) VALUES ('x');
-- line 350
UPDATE t SET n = 'x';
-- line 351
DELETE FROM t;
-- line 352
CREATE TABLE u (a);
-- line 353
DROP TABLE t;
-- line 354
ATTACH DATABASE 'FMT_x' AS x;
-- line 355
PRAGMA writable_schema = 1;
-- line 356
PRAGMA query_only = OFF;
-- line 357
SELECT load_extension('nothing');
-- line 358
VACUUM INTO 'FMT_x';
-- line 359
SELECT 1; DELETE FROM t;
-- line 360
WITH x AS (SELECT 1) DELETE FROM t;
-- line 373
INSERT INTO t (n) VALUES ('d'); SELECT count(*) FROM t;
-- line 381
SELECT count(*) FROM t;
-- line 390
SELECT max(id) FROM t;
-- line 409
CREATE TABLE t (a); INSERT INTO t VALUES (1);
-- line 416
DELETE FROM t;
-- line 417
PRAGMA query_only = OFF;
-- line 428
SELECT count(*) FROM t;
-- line 434
INSERT INTO t VALUES (2);

-- source: crates/drivers/sqlite/tests/objects_page.rs
-- line 40
CREATE TABLE t_FMT_i (id INTEGER PRIMARY KEY);
-- line 45
CREATE TABLE "FMT_t" (id INTEGER PRIMARY KEY);
-- line 47
CREATE VIEW v_FMT_i AS SELECT 1 AS x;
-- line 49
CREATE TRIGGER tr_a BEFORE INSERT ON t_00 BEGIN SELECT 1; END;
-- line 50
CREATE TRIGGER dup BEFORE INSERT ON t_01 BEGIN SELECT 1; END;
-- line 51
CREATE TRIGGER orders BEFORE INSERT ON t_02 BEGIN SELECT 1; END;
-- line 52
CREATE VIRTUAL TABLE fts USING fts5(body);
-- line 53
CREATE VIRTUAL TABLE rt USING rtree(id, x0, x1);
-- line 54
CREATE INDEX ix_t03 ON t_03 (id);
-- line 55
CREATE TABLE seq (id INTEGER PRIMARY KEY AUTOINCREMENT);
-- line 56
INSERT INTO seq DEFAULT VALUES;
-- line 57
CREATE TABLE libsql_vector_meta_shadow (name TEXT);

-- source: crates/drivers/sqlite/tests/properties.rs
-- line 29
CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t (v) VALUES ('a'), ('b');

-- source: crates/drivers/sqlite/tests/sort.rs
-- line 108
CREATE TABLE dbine_sort (id INTEGER PRIMARY KEY, "Grupo Mixto" TEXT, "Valor" INTEGER);
-- line 111
INSERT INTO dbine_sort VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/sqlite/tests/stats.rs
-- line 19
CREATE TABLE plain (v TEXT);
         CREATE TABLE indexed (id INTEGER PRIMARY KEY, k TEXT);
         CREATE INDEX indexed_k ON indexed (k);
         CREATE VIEW v AS SELECT * FROM plain;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 250)
         INSERT INTO plain SELECT 'x' || i FROM n;
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 40)
         INSERT INTO indexed (k) SELECT 'k' || (i % 7) FROM n;

-- source: crates/drivers/sqlite/tests/transfer.rs
-- line 112
CREATE TABLE t (id INTEGER PRIMARY KEY, i INTEGER, r REAL, s TEXT NOT NULL, b BLOB, n NUMERIC, d DATE);
-- line 125
INSERT INTO t VALUES (1, -9223372036854775808, 1.5, 'ñandú', x'00FF', 12.5, '2024-01-31');
         INSERT INTO t VALUES (2, NULL, NULL, '', NULL, NULL, NULL);
         INSERT INTO t VALUES (3, 9223372036854775807, -0.25, 'x', zeroblob(5242880), 7, 'no-date');
-- line 202
CREATE TABLE v (x INTEGER, k TEXT, PRIMARY KEY (k));
         INSERT INTO v VALUES (1, NULL);
         CREATE TABLE w (k TEXT PRIMARY KEY, x INTEGER) WITHOUT ROWID;
         CREATE TABLE z (k INTEGER PRIMARY KEY DESC, x INTEGER);
-- line 360
INSERT INTO t (id, s) VALUES (9, 'z');
-- line 439
CREATE TABLE u (k INTEGER, v TEXT);
-- line 506
CREATE TABLE f (id INTEGER, r REAL);
-- line 555
CREATE TABLE a (id INTEGER);
-- line 581
INSERT INTO a VALUES (1);
-- line 610
CREATE TABLE a (id INTEGER); CREATE TABLE b (id INTEGER);
-- line 648
CREATE TABLE a (id INTEGER); CREATE TABLE b (id INTEGER);
-- line 670
CREATE INDEX ib ON b(id);
-- line 693
CREATE TABLE a (id INTEGER);
-- line 715
CREATE TABLE t (id INTEGER PRIMARY KEY, s TEXT);
-- line 719
CREATE TABLE r (rowid TEXT, v INTEGER);
-- line 728
INSERT INTO r VALUES ('a', 1), ('b', 2), (NULL, 3);
-- line 736
CREATE TABLE t (id INTEGER PRIMARY KEY, s TEXT CHECK (length(randomblob(30000)) > 0));
-- line 741
CREATE TABLE r (rowid TEXT, v INTEGER); CREATE TABLE z (x INTEGER);
-- line 763
INSERT INTO z VALUES (1);
-- line 811
CREATE TABLE e (x INTEGER);
-- line 812
CREATE TABLE e (x INTEGER);
-- line 839
CREATE TABLE w (k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID; INSERT INTO w VALUES ('x', 1), ('y', 2);
-- line 842
CREATE VIEW huge AS WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000000000) SELECT x FROM c;
-- line 848
CREATE TABLE w (k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID; CREATE TABLE h (x INTEGER);
-- line 888
INSERT INTO h VALUES (1);
-- line 924
CREATE TABLE a (id INTEGER); CREATE TABLE b (id INTEGER); CREATE TABLE c (id INTEGER); CREATE TABLE z (k INTEGER);
-- line 954
INSERT INTO z VALUES (FMT_k);
-- line 1014
CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); CREATE TABLE keep (id INTEGER);
         CREATE TABLE u (id INTEGER, v TEXT); CREATE TABLE w (id INTEGER, v TEXT); CREATE VIEW tv AS SELECT id, v FROM t;
         WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) INSERT INTO t SELECT x, 'v' || x FROM c;
         INSERT INTO keep VALUES (7), (4001);
-- line 1111
CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); CREATE TABLE u (id INTEGER, v TEXT);
         WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 200000) INSERT INTO t SELECT x, printf('row %08d', x) FROM c;
-- line 1171
CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1);
-- line 1176
CREATE TABLE t (id INTEGER);
-- line 1220
CREATE TABLE big (id INTEGER PRIMARY KEY, a INTEGER, f REAL, s TEXT, b BLOB);
-- line 1305
CREATE TABLE t (id INTEGER PRIMARY KEY, m INTEGER, doble INTEGER GENERATED ALWAYS AS (m * 2) VIRTUAL);
         CREATE TABLE u (id INTEGER PRIMARY KEY, m INTEGER, doble INTEGER GENERATED ALWAYS AS (m * 2) VIRTUAL);
         INSERT INTO t (id, m) VALUES (1, 5), (2, 7);

-- source: crates/drivers/sqlite/tests/vectors.rs
-- line 72
CREATE TABLE v (id INTEGER PRIMARY KEY, e F32_BLOB(2), w F64_BLOB(2), b F1BIT_BLOB(3), q F8_BLOB(2), r FLOAT64);
                 CREATE TABLE w (id INTEGER PRIMARY KEY, e F32_BLOB(2), w F64_BLOB(2), b F1BIT_BLOB(3), q F8_BLOB(2), r FLOAT64);
-- line 246
CREATE TABLE t (id INTEGER PRIMARY KEY, a F32_BLOB(2), b F64_BLOB(2), c F16_BLOB(2), d FB16_BLOB(2), e F8_BLOB(2), f F1BIT_BLOB(2), g FLOAT64(2), s TEXT);
-- line 452
CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);
             CREATE TABLE docs_info (key TEXT PRIMARY KEY, value ANY);
             CREATE TABLE docs_chunks (chunk_id INTEGER PRIMARY KEY AUTOINCREMENT, size INTEGER NOT NULL, validity BLOB NOT NULL, rowids BLOB NOT NULL);
             CREATE TABLE docs_rowids (rowid INTEGER PRIMARY KEY AUTOINCREMENT, id, chunk_id INTEGER, chunk_offset INTEGER);
             CREATE TABLE docs_vector_chunks00 (rowid PRIMARY KEY, vectors BLOB NOT NULL);
             CREATE TABLE docs_metadatachunks00 (rowid PRIMARY KEY, data BLOB NOT NULL);
             CREATE TABLE docs_auxiliary (rowid INTEGER PRIMARY KEY, value00);
             CREATE TABLE docs_extra (id INTEGER PRIMARY KEY);
             PRAGMA writable_schema = ON;
             INSERT INTO sqlite_master (type, name, tbl_name, rootpage, sql)
               VALUES ('table', 'docs', 'docs', 0, 'CREATE VIRTUAL TABLE docs USING vec0(embedding float[3])');
             PRAGMA writable_schema = OFF;

-- source: crates/drivers/libsql/tests/compare.rs
-- line 64
CREATE TABLE cmpx_docs (
    id INTEGER PRIMARY KEY,
    titulo TEXT NOT NULL CHECK (length(titulo) > 0),
    n INT CONSTRAINT ck_n CHECK (n >= 0),
    CONSTRAINT ck_t CHECK (n < 1000 OR titulo <> '')
);
CREATE INDEX cmpx_ix_titulo ON cmpx_docs (titulo COLLATE NOCASE DESC, n);
CREATE INDEX cmpx_ix_lower ON cmpx_docs (lower(titulo)) WHERE n > 0;
CREATE VIRTUAL TABLE cmpx_fts USING fts5(titulo, cuerpo, tokenize = 'porter');
CREATE VIEW cmpx_v AS SELECT id, titulo FROM cmpx_docs;
-- line 77
CREATE TABLE cmpx_docs (
    id INTEGER PRIMARY KEY,
    titulo TEXT NOT NULL,
    n INT CONSTRAINT ck_n CHECK (n >= 10)
);
INSERT INTO cmpx_docs VALUES (1, 'uno', 20);
CREATE INDEX cmpx_ix_titulo ON cmpx_docs (titulo, n);
CREATE VIRTUAL TABLE cmpx_fts USING fts5(titulo);
CREATE VIRTUAL TABLE cmpx_sobra USING fts5(x);

-- source: crates/drivers/libsql/tests/index_usage.rs
-- line 42
CREATE TABLE ixu_p (id INTEGER PRIMARY KEY);
         CREATE TABLE ixu_t (id INTEGER PRIMARY KEY, p_id INTEGER REFERENCES ixu_p(id), a INTEGER, b INTEGER);
         CREATE INDEX ixu_a ON ixu_t (a);
         CREATE INDEX ixu_b ON ixu_t (b);
         INSERT INTO ixu_p VALUES (1);
         INSERT INTO ixu_t VALUES (1, 1, 1, 2), (2, 1, 2, 4), (3, 1, 3, 6);

-- source: crates/drivers/libsql/tests/integration.rs
-- line 60
DROP TABLE IF EXISTS pedidos; DROP TABLE IF EXISTS clientes; DROP VIEW IF EXISTS v_pedidos;
         CREATE TABLE clientes (id INTEGER PRIMARY KEY AUTOINCREMENT, nombre TEXT NOT NULL DEFAULT 'x', foto BLOB);
         CREATE TABLE pedidos (id INTEGER PRIMARY KEY, cliente_id INTEGER NOT NULL REFERENCES clientes (id) ON DELETE CASCADE,
                               total REAL, nota TEXT DEFAULT ';');
         CREATE INDEX ix_pedidos_cliente ON pedidos (cliente_id);
         CREATE VIEW v_pedidos AS SELECT id, total FROM pedidos;
         CREATE TRIGGER tr_pedidos AFTER INSERT ON pedidos BEGIN UPDATE pedidos SET nota = 'a;b' WHERE id = NEW.id; END;
         INSERT INTO clientes (nombre, foto) VALUES ('Ana', x'CAFE'), ('Beto', NULL);
         INSERT INTO pedidos (cliente_id, total) VALUES (1, 10.5), (2, 3), (1, 7);
-- line 95
SELECT c.nombre, c.foto, SUM(p.total) AS total, MIN(p.nota) FROM clientes c JOIN pedidos p ON p.cliente_id = c.id GROUP BY c.id ORDER BY c.id;
-- line 130
BEGIN; DELETE FROM pedidos WHERE id = 3;
-- line 131
SELECT COUNT(*) FROM pedidos;
-- line 134
SELECT COUNT(*) FROM pedidos;
-- line 161
SELECT * FROM pedidos WHERE cliente_id = 1; DELETE FROM pedidos WHERE id = 99;
-- line 206
DROP VIEW v_pedidos; DROP TABLE pedidos; DROP TABLE clientes;
-- line 230
SELECT 1;
-- line 232
PRAGMA foreign_keys;
-- line 253
DROP TABLE IF EXISTS sync_hijo;
-- line 254
DROP TABLE IF EXISTS sync_padre;
-- line 260
CREATE TABLE sync_padre (id INTEGER PRIMARY KEY, codigo INTEGER);
         CREATE TABLE sync_hijo (id INTEGER PRIMARY KEY, padre_id INTEGER REFERENCES sync_padre (id), nombre VARCHAR(20) NOT NULL, baja DATE);
         CREATE INDEX ix_sync_hijo_nombre ON sync_hijo (nombre);
         INSERT INTO sync_padre VALUES (1, 10), (5, 50);
         INSERT INTO sync_hijo VALUES (1, 1, 'uno', NULL);
-- line 330
SELECT nombre FROM sync_hijo;
-- line 357
CREATE TRIGGER tr AFTER INSERT ON t BEGIN SELECT 1; END;
SELECT [a;b] FROM t;
-- line 361
DROP TABLE IF EXISTS tx_t;
-- line 362
CREATE TABLE tx_t (id INTEGER PRIMARY KEY);
-- line 385
SELECT 1;
-- line 391
INSERT INTO tx_t VALUES (1);
-- line 401
INSERT INTO tx_t VALUES (2);
-- line 404
SELECT group_concat(id) FROM tx_t;
-- line 406
DROP TABLE tx_t;
-- line 418
DROP TABLE IF EXISTS ro_t; CREATE TABLE ro_t (id INTEGER PRIMARY KEY, n TEXT); INSERT INTO ro_t (n) VALUES ('a'), ('b'), ('c');
-- line 421
SELECT id, n FROM ro_t ORDER BY id;
-- line 435
INSERT INTO ro_t (n) VALUES ('x');
-- line 436
UPDATE ro_t SET n = 'x';
-- line 437
DELETE FROM ro_t;
-- line 438
CREATE TABLE ro_u (a);
-- line 439
DROP TABLE ro_t;
-- line 440
ATTACH DATABASE '/tmp/dbine-ro.db' AS x;
-- line 441
PRAGMA writable_schema = 1;
-- line 442
PRAGMA query_only = OFF;
-- line 443
SELECT load_extension('nothing');
-- line 444
VACUUM INTO '/tmp/dbine-ro.db';
-- line 445
SELECT 1; DELETE FROM ro_t;
-- line 446
WITH x AS (SELECT 1) DELETE FROM ro_t;
-- line 459
INSERT INTO ro_t (n) VALUES ('d');
-- line 461
SELECT count(*) FROM ro_t;
-- line 475
SELECT count(*) FROM ro_t;
-- line 477
DROP TABLE ro_t;

-- source: crates/drivers/libsql/tests/objects_page.rs
-- line 53
CREATE TABLE "FMT_t" (id INTEGER PRIMARY KEY);
-- line 55
CREATE VIEW dbp_v_FMT_i AS SELECT 1 AS x;
-- line 57
CREATE TRIGGER dbp_tr_a BEFORE INSERT ON dbp_t_00 BEGIN SELECT 1; END;
-- line 58
CREATE TRIGGER dbp_dup BEFORE INSERT ON dbp_t_01 BEGIN SELECT 1; END;
-- line 59
CREATE TRIGGER dbp_orders BEFORE INSERT ON dbp_t_02 BEGIN SELECT 1; END;
-- line 169
CREATE VIRTUAL TABLE dbp_fts USING fts5(body);

-- source: crates/drivers/libsql/tests/sort.rs
-- line 123
CREATE TABLE dbine_sort (id INTEGER PRIMARY KEY, "Grupo Mixto" TEXT, "Valor" INTEGER);
-- line 126
INSERT INTO dbine_sort VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/libsql/tests/transfer.rs
-- line 286
INSERT INTO FMT_t (s) VALUES ('after');
-- line 455
INSERT INTO FMT_t (id, s) VALUES (-1, 'other');
-- line 621
INSERT INTO FMT_t WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20000) SELECT FMT_exprs FROM n;
-- line 892
INSERT INTO FMT_t (id, s) VALUES (-1, 'other');

-- source: crates/drivers/libsql/tests/vector_search.rs
-- line 194
CREATE TABLE dbine_e2e_vsearch_items (id INTEGER PRIMARY KEY, cat TEXT, v F32_BLOB(3), d F64_BLOB(3), h F16_BLOB(3), b F1BIT_BLOB(3));
-- line 200
CREATE INDEX dbine_e2e_vsearch_items_v ON dbine_e2e_vsearch_items (libsql_vector_idx(v, 'metric=cosine'));
-- line 205
CREATE INDEX dbine_e2e_vsearch_items_h ON dbine_e2e_vsearch_items (libsql_vector_idx(h, 'metric=l2'));
-- line 211
INSERT INTO dbine_e2e_vsearch_items VALUES
                 (1, 'a', vector32('[1,0,0]'), vector64('[1,0,0]'), vector16('[1,0,0]'), vector1bit('[1,0,0]')),
                 (2, 'b', vector32('[0,1,0]'), vector64('[0,1,0]'), vector16('[0,1,0]'), vector1bit('[0,1,1]')),
                 (3, 'a', vector32('[0.9,0.1,0]'), vector64('[0.9,0.1,0]'), vector16('[0.9,0.1,0]'), vector1bit('[1,1,0]'));

-- source: crates/drivers/libsql/tests/vectors.rs
-- line 234
CREATE DATABASE FMT_pg_table;
-- line 235
CREATE EXTENSION vector;
-- line 264
CREATE INDEX "FMT_name_emb" ON "FMT_name" (libsql_vector_idx("emb", 'metric=cosine', 'max_neighbors=16'));
-- line 301
CREATE INDEX "FMT_name_emb64" ON "FMT_name" (libsql_vector_idx(emb64));
-- line 471
CREATE INDEX "FMT_name_emb64" ON "FMT_name" (libsql_vector_idx(emb64));
-- line 614
CREATE TABLE FMT_pg_table (id int PRIMARY KEY, emb vector(3)); INSERT INTO FMT_pg_table VALUES (1, '[0.25,-1,3]'), (2, '[1e-7,0,1]');
-- line 630
CREATE TABLE "FMT_from_pg" (id INTEGER PRIMARY KEY, emb F32_BLOB(3));
-- line 878
CREATE TABLE "FMT_name" (id INTEGER PRIMARY KEY, bits F1BIT_BLOB(8));
CREATE INDEX "FMT_name_bits" ON "FMT_name" (libsql_vector_idx(bits, 'metric=l2'));
INSERT INTO "FMT_name" VALUES (1, vector1bit('[1,0,1,0,1,0,1,0]')), (2, vector1bit('[0,1,0,1,0,1,0,1]'));
-- line 887
CREATE TABLE "FMT_refused" (a F32_BLOB(8), b F32_BLOB);
-- line 895
CREATE INDEX "FMT_refused_x" ON "FMT_refused" (libsql_vector_idx(FMT_key));
-- line 958
INSERT INTO "FMT_copy" SELECT * FROM "FMT_name";


-- source: valid SQL the parser doesn't read (review of the syntax check)
INSERT OR IGNORE INTO t VALUES (1);
INSERT INTO t VALUES (1) ON CONFLICT (a) DO NOTHING;
UPDATE OR REPLACE t SET a = 1;
SELECT * FROM t INDEXED BY i;
SELECT * FROM t NOT INDEXED;
SELECT a FROM t WHERE a GLOB 'x*';
SELECT json_extract(j, '$.a'), j ->> '$.b' FROM t;
DELETE FROM t WHERE a = 1 RETURNING *;
SELECT a FROM t LIMIT 1 OFFSET 2;
