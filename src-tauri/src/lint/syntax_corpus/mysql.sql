-- source: crates/drivers/mysql/tests/backup.rs
-- line 156
CREATE TABLE IF NOT EXISTS dbine_bk (title TEXT);
-- line 176
CREATE DATABASE IF NOT EXISTS dbine_bk;
-- line 179
CREATE TABLE IF NOT EXISTS dbine_bk.m (ts TIMESTAMP TIME INDEX, v DOUBLE);
-- line 184
INSERT INTO dbine_bk.m VALUES (1000, 1.5), (2000, 2.5);
-- line 225
CREATE DATABASE dbine_bk;
-- line 226
CREATE TABLE dbine_bk.t (id INT, v VARCHAR(10)) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ("replication_num" = "1");
-- line 229
INSERT INTO dbine_bk.t VALUES (1, 'uno'), (2, 'dos');
-- line 259
CREATE DATABASE dbine_bk2;

-- source: crates/drivers/mysql/tests/blocking.rs
-- line 54
CREATE DATABASE IF NOT EXISTS dbine_lock; DROP TABLE IF EXISTS dbine_lock.t;
         CREATE TABLE dbine_lock.t (id INT PRIMARY KEY, v INT); INSERT INTO dbine_lock.t VALUES (1, 0);

-- source: crates/drivers/mysql/tests/compare.rs
-- line 312
CREATE TABLE docs (
  id int NOT NULL PRIMARY KEY,
  titulo varchar(200) NOT NULL,
  cuerpo text,
  cjk text,
  g point NOT NULL SRID 0,
  precio int,
  estado varchar(10),
  CONSTRAINT ck_precio CHECK (precio > 0),
  CONSTRAINT ck_estado CHECK (estado <> 'x') NOT ENFORCED,
  KEY ix_pre (titulo(20) DESC, precio) COMMENT 'prefijo',
  KEY ix_fn ((lower(titulo)), precio DESC) INVISIBLE,
  FULLTEXT KEY ft (cuerpo),
  FULLTEXT KEY ft_ng (cjk) WITH PARSER ngram,
  SPATIAL KEY sp (g),
  UNIQUE KEY u (estado)
);
CREATE TABLE mem (id int, KEY ib (id) USING BTREE, KEY ih (id)) ENGINE=MEMORY;
CREATE TABLE nuevo (id int PRIMARY KEY, n int CHECK (n <> 0), KEY ix_n ((n * 2)));
-- line 332
CREATE TABLE docs (
  id int NOT NULL PRIMARY KEY,
  titulo varchar(200) NOT NULL,
  cuerpo text,
  cjk text,
  g point NOT NULL,
  precio int,
  estado varchar(10),
  CONSTRAINT ck_precio CHECK (precio > 10),
  CONSTRAINT ck_estado CHECK (estado <> 'x'),
  CONSTRAINT ck_viejo CHECK (precio < 1000),
  KEY ix_pre (titulo(10), precio),
  KEY ix_fn ((upper(titulo)), precio),
  FULLTEXT KEY ft_ng (cjk),
  KEY u (estado)
);
CREATE TABLE mem (id int, KEY ib (id), KEY ih (id)) ENGINE=MEMORY;
-- line 414
CREATE SEQUENCE seq_folio START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE docs (
  id int NOT NULL PRIMARY KEY,
  titulo varchar(200) NOT NULL,
  cuerpo text,
  g point NOT NULL,
  precio int,
  q int CHECK (q < 20),
  j json,
  estado varchar(10),
  CONSTRAINT ck_precio CHECK (precio > 0),
  KEY ix_pre (titulo(20) DESC, precio) COMMENT 'prefijo',
  KEY ix_ig (precio) IGNORED,
  FULLTEXT KEY ft (cuerpo),
  SPATIAL KEY sp (g),
  UNIQUE KEY u (cuerpo) USING HASH
);
-- line 432
CREATE SEQUENCE seq_folio;
CREATE SEQUENCE seq_extra;
CREATE TABLE docs (
  id int NOT NULL PRIMARY KEY,
  titulo varchar(200) NOT NULL,
  cuerpo text,
  g point NOT NULL,
  precio int,
  q int CHECK (q < 10),
  j longtext,
  estado varchar(10),
  CONSTRAINT ck_precio CHECK (precio > 10),
  CONSTRAINT ck_viejo CHECK (precio < 1000),
  KEY ix_pre (titulo(10), precio),
  KEY ix_ig (precio)
);
-- line 516
CREATE SEQUENCE seq_folio START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE docs (
  id int NOT NULL PRIMARY KEY NONCLUSTERED,
  titulo varchar(200) NOT NULL,
  precio int,
  estado varchar(10),
  CONSTRAINT ck_precio CHECK (precio > 0),
  KEY ix_pre (titulo(20), precio) COMMENT 'prefijo',
  KEY ix_fn ((lower(titulo))) INVISIBLE,
  UNIQUE KEY u (estado)
);
CREATE TABLE agrupada (id varchar(10) PRIMARY KEY CLUSTERED, n int CHECK (n <> 0));
-- line 529
CREATE SEQUENCE seq_folio;
CREATE SEQUENCE seq_extra;
CREATE TABLE docs (
  id int NOT NULL PRIMARY KEY NONCLUSTERED,
  titulo varchar(200) NOT NULL,
  precio int,
  estado varchar(10),
  CONSTRAINT ck_precio CHECK (precio > 10),
  CONSTRAINT ck_viejo CHECK (precio < 1000),
  KEY ix_pre (titulo(10), precio),
  KEY ix_fn ((upper(titulo))),
  KEY u (estado)
);
-- line 600
CREATE TABLE docs (id int NOT NULL, a varchar(50), b varchar(200), p int,
           INDEX ix_a (a) USING BITMAP COMMENT 'bm', INDEX ng (b) USING NGRAMBF ('gram_num' = '4', 'bloom_filter_fpp' = '0.05'))
         DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ('replication_num' = '1', 'bloom_filter_columns' = 'p');
         ALTER TABLE docs ADD ROLLUP r_ab (a, b);
-- line 606
CREATE TABLE docs (id int NOT NULL, a varchar(50), b varchar(200), p int,
           INDEX ix_a (a) USING BITMAP, INDEX ng (b) USING NGRAMBF ('gram_num' = '3', 'bloom_filter_fpp' = '0.05'))
         DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ('replication_num' = '1');
         ALTER TABLE docs ADD ROLLUP r_ab (b);
-- line 656
CREATE TABLE m (ts TIMESTAMP TIME INDEX, host STRING INVERTED INDEX, msg STRING FULLTEXT INDEX WITH(analyzer = 'English', case_sensitive = 'false'), tr STRING SKIPPING INDEX WITH(granularity = '1024'), v DOUBLE, PRIMARY KEY(host)) WITH (ttl = '7d', 'compaction.type' = 'twcs', 'compaction.twcs.time_window' = '1h');
-- line 657
CREATE TABLE m (ts TIMESTAMP TIME INDEX, host STRING, msg STRING FULLTEXT INDEX WITH(analyzer = 'English', case_sensitive = 'false', granularity = '2048'), tr STRING, v DOUBLE, PRIMARY KEY(host)) WITH (ttl = '1d');
-- line 707
CREATE TABLE dbine_cmp_src (title text, n integer) morphology='stem_en' min_infix_len='3';
-- line 713
CREATE TABLE dbine_cmp (title text, n integer) min_infix_len='2';
-- line 778
CREATE TABLE FMT_name (id int NOT NULL PRIMARY KEY, nombre varchar(50) NULLFMT_cc)FMT_tcFMT_table_opts;
-- line 799
CREATE TABLE FMT_name (id int NOT NULL, nombre varchar(50) NULLFMT_cc) DUPLICATE KEY(id)FMT_tc DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ('replication_num' = '1');
-- line 822
CREATE TABLE FMT_name (ts TIMESTAMP TIME INDEX, host STRING, v DOUBLEFMT_cc, PRIMARY KEY(host))FMT_tc;
-- line 957
CREATE TABLE padre (id int NOT NULL PRIMARY KEY, codigo int, UNIQUE KEY u_codigo (codigo));
CREATE TABLE hijo (
  id int NOT NULL PRIMARY KEY,
  padre_id int,
  n int,
  extra varchar(10),
  sin_uso int,
  KEY ix_sin_uso (sin_uso),
  KEY ix_n (n),
  CONSTRAINT fk_hijo_padre FOREIGN KEY (padre_id) REFERENCES padre (id),
  CONSTRAINT ck_n CHECK (n > 0)
);
CREATE TABLE otro (id int NOT NULL PRIMARY KEY, padre_id int, CONSTRAINT fk_otro_padre FOREIGN KEY (padre_id) REFERENCES padre (id));
CREATE TABLE nieto (id int NOT NULL PRIMARY KEY, hijo_id int, CONSTRAINT fk_nieto_hijo FOREIGN KEY (hijo_id) REFERENCES hijo (id));
CREATE TABLE suelta (id int NOT NULL, v int, PRIMARY KEY (id));
CREATE VIEW v_hijo AS SELECT id, n FROM hijo;
CREATE VIEW v_v AS SELECT id FROM v_hijo;
CREATE FUNCTION f_doble(x int) RETURNS int DETERMINISTIC RETURN x * 2;
CREATE PROCEDURE p_nada() BEGIN SELECT 1; END;
CREATE TRIGGER tg_hijo BEFORE INSERT ON hijo FOR EACH ROW SET NEW.n = f_doble(NEW.n);

-- source: crates/drivers/mysql/tests/create_database.rs
-- line 153
CREATE PLACEMENT POLICY IF NOT EXISTS dbine_pp FOLLOWERS=1;

-- source: crates/drivers/mysql/tests/data_script.rs
-- line 100
CREATE DATABASE FMT_db;
-- line 105
CREATE TABLE bytes (
            id int PRIMARY KEY, b binary(4), vb varbinary(10), bl blob, empty_bl blob,
            bt bit(8), g geometry, p point, txt varchar(10), big longblob, long_txt mediumtext
        );
        INSERT INTO bytes VALUES
          (1, X'00FF2700', X'0A0B', X'DEADBEEF00', X'', b'00000010',
           ST_GeomFromText('LINESTRING(0 0, 1 1)'), POINT(1, -1), '0x41',
           REPEAT(X'00FF2780DEADBEEF', 131072), REPEAT('ñ''x\\', 50000)),
          (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);

-- source: crates/drivers/mysql/tests/dependents.rs
-- line 96
CREATE DATABASE FMT_n;
-- line 98
create database;
-- line 131
CREATE TABLE clientes (id INT PRIMARY KEY, nombre VARCHAR(20), CONSTRAINT ck_nombre CHECK (nombre <> ''));
-- line 134
CREATE INDEX ix_nombre ON clientes (nombre);
-- line 135
CREATE TABLE pedidos (id INT PRIMARY KEY, cliente_id INT, CONSTRAINT fk_pedidos_clientes FOREIGN KEY (cliente_id) REFERENCES clientes (id));
-- line 138
CREATE TABLE bitacora (id INT);
-- line 140
CREATE TABLE FMT_other.lineas (id INT PRIMARY KEY, cliente_id INT, CONSTRAINT fk_lineas_clientes FOREIGN KEY (cliente_id) REFERENCES FMT_db.clientes (id));
-- line 143
CREATE FUNCTION f_doble(x INT) RETURNS INT DETERMINISTIC RETURN x * 2;
-- line 144
CREATE VIEW v_pedidos AS SELECT p.id, c.nombre, f_doble(p.id) AS doble FROM pedidos p JOIN clientes c ON c.id = p.cliente_id;
-- line 147
CREATE VIEW v_ids AS SELECT id FROM clientes;
-- line 148
CREATE VIEW FMT_other.v_lejos AS SELECT id FROM FMT_db.clientes;
-- line 149
CREATE VIEW v_sobre_vista AS SELECT id FROM v_ids;
-- line 150
CREATE VIEW v_clientes_viejos AS SELECT 1 AS x;
-- line 151
CREATE PROCEDURE p_alta() BEGIN INSERT INTO clientes (id) VALUES (1); SELECT f_doble(id) FROM clientes; END;
-- line 154
CREATE TRIGGER tg_pedidos AFTER INSERT ON pedidos FOR EACH ROW INSERT INTO bitacora SELECT id FROM clientes;

-- source: crates/drivers/mysql/tests/fk_jump.rs
-- line 145
CREATE DATABASE dbine_fk;
-- line 148
CREATE TABLE `Pedidos` (region varchar(10), num int, cliente varchar(20), PRIMARY KEY (region, num));
-- line 149
CREATE TABLE lineas (id int PRIMARY KEY, p_num int, p_region varchar(10), FOREIGN KEY (p_region, p_num) REFERENCES `Pedidos` (region, num));
-- line 152
INSERT INTO `Pedidos` VALUES ('sur', 1, 'Ana'), ('sur', 2, 'Beto'), ('norte', 1, 'Carla');
-- line 155
INSERT INTO lineas VALUES (10, 1, 'sur'), (11, 1, 'sur'), (12, 1, 'norte'), (13, NULL, NULL);

-- source: crates/drivers/mysql/tests/functions.rs
-- line 110
CREATE FUNCTION doble(x int) RETURNS int DETERMINISTIC COMMENT 'El doble' RETURN x * 2;
-- line 293
CREATE ALIAS FUNCTION enmascarar(INT) WITH PARAMETER(id) AS CONCAT(LEFT(id, 3), '****');

-- source: crates/drivers/mysql/tests/health.rs
-- line 87
CREATE TABLE clientes (id INT PRIMARY KEY, a INT, b INT, KEY ix_a (a), KEY ix_ab (a, b));
-- line 90
INSERT INTO clientes VALUES (1, 1, 1), (2, 2, 2);
-- line 91
CREATE TABLE sin_pk (v INT);
-- line 94
CREATE TABLE latina (id INT PRIMARY KEY, t VARCHAR(10)) DEFAULT CHARSET = latin1;
-- line 100
CREATE TABLE vieja (id INT PRIMARY KEY) ENGINE = MyISAM;
-- line 122
ALTER TABLE `dbine_health`.`clientes` DROP INDEX `ix_a`;

-- source: crates/drivers/mysql/tests/index_toggle.rs
-- line 104
CREATE DATABASE dbine_ixtoggle;
-- line 111
CREATE TABLE pedidos (id INT PRIMARY KEY, fecha DATE, KEY ix_fecha (fecha));
-- line 116
INSERT INTO pedidos VALUES (1, '2026-01-01'), (2, '2026-02-01');

-- source: crates/drivers/mysql/tests/index_usage.rs
-- line 109
CREATE DATABASE dbine_ixu;
-- line 114
CREATE TABLE p (id INT PRIMARY KEY);
-- line 115
INSERT INTO p VALUES (1), (2);
-- line 118
CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, pid INT, KEY ix_seeked (a), KEY ix_untouched (b DESC), CONSTRAINT fk_t_p FOREIGN KEY (pid) REFERENCES p (id));
-- line 123
INSERT INTO t (id, a, b, pid) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) SELECT i, i, i, 1 FROM n;
-- line 291
CREATE USER dbine_ixu_ro IDENTIFIED BY 'Pw_ixu_1';
-- line 433
CREATE USER dbine_ixu_ro IDENTIFIED BY 'Pw_ixu_1';
-- line 480
INSERT INTO t (id, a, b, pid) VALUES (1001, 1, 1, 1), (1002, 2, 2, 1);
-- line 517
CREATE DATABASE IF NOT EXISTS dbine_ixu;
-- line 522
CREATE TABLE t (ts TIMESTAMP TIME INDEX, host STRING, v DOUBLE, PRIMARY KEY (host));

-- source: crates/drivers/mysql/tests/integration.rs
-- line 76
DROP DATABASE IF EXISTS dbine_t; CREATE DATABASE dbine_t;
-- line 86
CREATE TABLE items (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(40) NOT NULL DEFAULT 'x', price DECIMAL(10,2), data BLOB);
         INSERT INTO items (name, price, data) VALUES ('a', 1.5, x'CAFE'), ('b', 2, NULL), ('c', NULL, NULL);
         CREATE VIEW v_items AS SELECT id, name FROM items;
-- line 94
CREATE PROCEDURE noop() SELECT 1;
-- line 95
CREATE FUNCTION add_one(x INT) RETURNS INT DETERMINISTIC RETURN x + 1;
-- line 96
CREATE TRIGGER items_trg BEFORE INSERT ON items FOR EACH ROW SET NEW.price = NEW.price;
-- line 138
table DDL;
-- line 167
SELECT 1;
-- line 170
SELECT * FROM items;
-- line 182
UPDATE items SET price = 3 WHERE name <> 'a'; SELECT 1;
-- line 203
SELECT 1;
-- line 209
INSERT INTO items (name) VALUES ('z');
-- line 222
DROP DATABASE dbine_t;
-- line 313
DROP TABLE IF EXISTS items;
-- line 314
CREATE TABLE items (name text, price float);
-- line 315
INSERT INTO items (id, name, price) VALUES (1, 'a', 1.5), (2, 'b', 2), (3, 'c', 3);
-- line 329
DROP TABLE IF EXISTS items;
-- line 330
CREATE TABLE items (ts TIMESTAMP TIME INDEX, host STRING PRIMARY KEY, v DOUBLE);
-- line 331
INSERT INTO items VALUES (1000, 'a', 1.5), (2000, 'b', 2), (3000, 'c', 3);
-- line 371
DROP DATABASE IF EXISTS dbine_plan; CREATE DATABASE dbine_plan;
-- line 378
CREATE TABLE a (id int PRIMARY KEY, g int, KEY (g));
         CREATE TABLE b (id int PRIMARY KEY, a_id int);
         INSERT INTO a (id, g) SELECT x.i * 10 + y.i, (x.i * 10 + y.i) % 10
           FROM (SELECT 0 i UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
                 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) x,
                (SELECT 0 i UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
                 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) y;
         INSERT INTO b SELECT id, id % 50 FROM a;
-- line 398
SELECT /*+ NO_INDEX(a) */ a.g, count(*) FROM a JOIN b ON b.a_id = a.id GROUP BY a.g;
         DELETE FROM b WHERE id < 10;
         UPDATE b SET a_id = 0 WHERE id < 10;
-- line 414
SELECT count(*) FROM b;
-- line 419
SELECT count(*) FROM a WHERE g = 3; DELETE FROM b WHERE id < 10; SELECT count(*) FROM b;
-- line 448
DROP DATABASE dbine_plan;
-- line 506
DROP DATABASE IF EXISTS dbine_ddl; DROP DATABASE IF EXISTS dbine_ddl2;
-- line 518
CREATE TABLE clientes (
            id INT AUTO_INCREMENT PRIMARY KEY COMMENT 'clave',
            email VARCHAR(100) NOT NULL,
            nombre VARCHAR(50) DEFAULT 'sin \\ nombre',
            activo BOOLEAN NOT NULL DEFAULT TRUE,
            alta TIMESTAMP NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP,
            UNIQUE KEY uq_email (email)
          ) COMMENT='Clientes';
          CREATE TABLE pedidos (
            id INT AUTO_INCREMENT PRIMARY KEY,
            cliente_id INT NOT NULL,
            total DECIMAL(10,2) NOT NULL DEFAULT 0,
            con_iva DECIMAL(10,2) AS (total * 1.21) VIRTUAL,
            nota TEXT,
            KEY ix_total (total),
            KEY ix_nota (nota(20)),
            CONSTRAINT fk_ped_cli FOREIGN KEY (cliente_id) REFERENCES clientes (id) ON DELETE CASCADE
          );
          CREATE TABLE lineas (
            pedido_id INT NOT NULL,
            n INT NOT NULL,
            producto VARCHAR(40) NOT NULL DEFAULT 'x',
            PRIMARY KEY (pedido_id, n),
            CONSTRAINT fk_lin_ped FOREIGN KEY (pedido_id) REFERENCES pedidos (id) ON UPDATE CASCADE
          );
-- line 547
ALTER TABLE lineas ADD codigo VARCHAR(36) DEFAULT (concat('a', 'b')), ADD cantidad INT DEFAULT (1 + 1);
-- line 625
SELECT nombre, activo FROM clientes ORDER BY id;
-- line 669
DROP DATABASE IF EXISTS dbine_ddl; DROP DATABASE IF EXISTS dbine_ddl2;
-- line 681
CREATE TABLE cpu (ts TIMESTAMP(3) TIME INDEX DEFAULT current_timestamp(), host STRING COMMENT 'm\\q', dc STRING DEFAULT 'eu',
            v DOUBLE DEFAULT 1.5, ok BOOLEAN, PRIMARY KEY (host, dc)) WITH (comment = 'uso de cpu');
          CREATE TABLE ev (t TIMESTAMP NOT NULL, msg STRING, TIME INDEX (t));
-- line 721
SELECT host FROM cpu ORDER BY ts;
-- line 745
DROP TABLE IF EXISTS dbine_src; DROP TABLE IF EXISTS dbine_copy;
-- line 749
CREATE TABLE dbine_src (title text, price float, n integer, big bigint, ok bool, tags multi, meta json, s string, ts timestamp);
-- line 815
SELECT title FROM dbine_copy WHERE id = 1;
-- line 819
DROP TABLE dbine_src; DROP TABLE dbine_copy;
-- line 838
CREATE DATABASE IF NOT EXISTS dbine_mon; CREATE TABLE IF NOT EXISTS dbine_mon.t (id INT PRIMARY KEY, v INT); REPLACE INTO dbine_mon.t VALUES (1, 1);
-- line 845
BEGIN; SELECT * FROM dbine_mon.t WHERE id = 1 FOR UPDATE;
-- line 854
SET innodb_lock_wait_timeout = 4; UPDATE dbine_mon.t SET v = 2 WHERE id = 1;
-- line 862
SELECT SLEEP(3);
-- line 934
DROP DATABASE IF EXISTS dbine_mon;
-- line 1007
CREATE DATABASE IF NOT EXISTS dbine_prof;
-- line 1009
create database;
-- line 1015
SELECT COUNT(*) FROM dbine_prof_t;
-- line 1020
DROP TABLE IF EXISTS dbine_prof_t;
-- line 1023
CREATE TABLE dbine_prof_t (title text, n int);
-- line 1039
INSERT INTO dbine_prof_t (id, title, n) VALUES (1, 'w', 0), (2, 'w', 7919), (3, 'w', 15838);
-- line 1060
SELECT SLEEP(1), 1 AS FMT_marker_slow;
-- line 1062
SELECT COUNT(DISTINCT value % 10000019) AS FMT_marker_slow FROM generate_series(1, 100000000);
-- line 1067
SELECT SLEEP(0.6), 1 AS FMT_marker_slow;
-- line 1069
SELECT 1 AS FMT_marker_fast;

-- source: crates/drivers/mysql/tests/jobs.rs
-- line 231
CREATE DATABASE dbine_test_jobs_db;
-- line 236
CREATE USER 'dbine_test_jobs_u'@'%' IDENTIFIED BY 'dbine-Test-9';
-- line 248
CREATE DEFINER = 'dbine_test_jobs_u'@'%' EVENT dbine_test_jobs_db.dbine_test_jobs_daily
                   ON SCHEDULE EVERY 1 DAY STARTS '2026-01-01 03:00:00'
                   COMMENT 'purga diaria' DO DELETE FROM dbine_test_jobs_db.t WHERE 1 = 0;
-- line 261
CREATE EVENT dbine_test_jobs_db.dbine_test_jobs_zoned ON SCHEDULE EVERY 1 DAY STARTS '2026-01-01 03:00:00' DO SELECT 1;
-- line 274
CREATE TABLE dbine_test_jobs_db.t (id INT);
-- line 394
CREATE EVENT dbine_test_jobs_db.dbine_test_jobs_sleep ON SCHEDULE EVERY 1 SECOND ON COMPLETION PRESERVE DO SELECT SLEEP(FMT_secs);
-- line 452
CREATE ROLE dbine_test_jobs_role;
-- line 456
CREATE USER 'dbine_test_jobs_r'@'%' IDENTIFIED BY 'dbine-Test-9';
-- line 538
CREATE DATABASE dbine_test_jobs_db;
-- line 541
CREATE TABLE dbine_test_jobs_db.t (id INT, ts DATETIME) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES('replication_num'='1');
-- line 551
CREATE MATERIALIZED VIEW dbine_test_jobs_db.dbine_test_jobs_mv DISTRIBUTED BY HASH(id) REFRESH ASYNC EVERY(INTERVAL 1 HOUR) PROPERTIES('replication_num'='1') AS SELECT id, count(*) AS c FROM dbine_test_jobs_db.t GROUP BY id;
-- line 590
INSERT INTO dbine_test_jobs_db.t SELECT 1, now();
-- line 685
CREATE DATABASE dbine_test_jobs_db2;
-- line 688
CREATE TABLE dbine_test_jobs_db2.t (id INT) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES('replication_num'='1');
-- line 698
CREATE USER 'dbine_test_jobs_u'@'%' IDENTIFIED BY 'dbine-Test-9';
-- line 752
CREATE DATABASE dbine_test_jobs_db;
-- line 755
CREATE TABLE dbine_test_jobs_db.t (id INT, ts DATETIME) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES('replication_num'='1');
-- line 766
CREATE JOB dbine_test_jobs_job ON SCHEDULE EVERY 1 MINUTE STARTS 'FMT_starts' COMMENT 'cada minuto' DO INSERT INTO dbine_test_jobs_db.t SELECT 1, now();
-- line 771
CREATE MATERIALIZED VIEW dbine_test_jobs_db.dbine_test_jobs_mv BUILD IMMEDIATE REFRESH AUTO ON SCHEDULE EVERY 1 HOUR DISTRIBUTED BY RANDOM BUCKETS 1 PROPERTIES('replication_num'='1') AS SELECT id, count(*) AS c FROM dbine_test_jobs_db.t GROUP BY id;
-- line 802
INSERT INTO dbine_test_jobs_db.t SELECT 1, now();
-- line 897
CREATE JOB dbine_test_jobs_bare ON SCHEDULE EVERY 1 HOUR STARTS '2030-01-01 00:00:00' DO INSERT INTO t SELECT 2, now();
-- line 911
INSERT INTO t SELECT 2, now();
-- line 917
CREATE USER 'dbine_test_jobs_u'@'%' IDENTIFIED BY 'dbine-Test-9';

-- source: crates/drivers/mysql/tests/lineage.rs
-- line 59
CREATE DATABASE dbine_lin_a; CREATE DATABASE dbine_lin_b;
         CREATE TABLE dbine_lin_b.items (id INT PRIMARY KEY);
         CREATE TABLE dbine_lin_a.clientes (id INT PRIMARY KEY);
         CREATE TABLE dbine_lin_a.pedidos (id INT PRIMARY KEY, cliente_id INT,
           CONSTRAINT fk_cli FOREIGN KEY (cliente_id) REFERENCES clientes (id));
         CREATE TABLE dbine_lin_a.aislada (id INT);
         CREATE VIEW dbine_lin_a.v_base AS SELECT id FROM dbine_lin_a.clientes;
         CREATE VIEW dbine_lin_a.v_pedidos AS
           SELECT p.id FROM dbine_lin_a.pedidos p JOIN dbine_lin_a.v_base b ON b.id = p.cliente_id
           JOIN dbine_lin_b.items i ON i.id = p.id;
-- line 71
CREATE TRIGGER dbine_lin_a.tg_pedidos BEFORE INSERT ON dbine_lin_a.pedidos FOR EACH ROW SET NEW.cliente_id = NEW.cliente_id;
-- line 72
CREATE PROCEDURE dbine_lin_a.p_reporte() SELECT COUNT(*) FROM dbine_lin_a.v_pedidos;
-- line 73
CREATE EVENT dbine_lin_a.e_noche ON SCHEDULE EVERY 1 DAY DISABLE DO CALL dbine_lin_a.p_reporte();

-- source: crates/drivers/mysql/tests/objects_page.rs
-- line 66
CREATE TABLE `FMT_name` (id INT PRIMARY KEY);
-- line 72
CREATE TABLE `FMT_name` (id INT) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ('replication_num' = '1');
-- line 78
CREATE TABLE `FMT_name` (ts TIMESTAMP TIME INDEX, v INT);
-- line 87
CREATE VIEW v_FMT_i AS SELECT 1 AS x;
-- line 96
CREATE PROCEDURE p_a() SELECT 1;
-- line 97
CREATE PROCEDURE P_b() SELECT 2;
-- line 98
CREATE PROCEDURE dup() SELECT 3;
-- line 99
CREATE FUNCTION f_a() RETURNS INT DETERMINISTIC RETURN 1;
-- line 100
CREATE FUNCTION f_b() RETURNS INT DETERMINISTIC RETURN 2;
-- line 101
CREATE TRIGGER tr_a BEFORE INSERT ON t_00 FOR EACH ROW SET NEW.id = NEW.id;
-- line 103
CREATE TRIGGER dup BEFORE INSERT ON t_01 FOR EACH ROW SET NEW.id = NEW.id;
-- line 110
CREATE SEQUENCE s_a;
-- line 110
CREATE SEQUENCE S_b;
-- line 258
CREATE DATABASE dbine_pages;
-- line 332
CREATE MATERIALIZED VIEW mv_a DISTRIBUTED BY HASH(id) BUCKETS 1 REFRESH MANUAL PROPERTIES ('replication_num' = '1') AS SELECT id FROM t_00;

-- source: crates/drivers/mysql/tests/permissions.rs
-- line 89
CREATE USER 'dbine_perm'@'%' IDENTIFIED BY 'Pw_12345!x'; CREATE ROLE 'dbine_perm_r'; GRANT PROCESS, BACKUP_ADMIN ON *.* TO 'dbine_perm_r'; GRANT CREATE, DROP ON `dbine\_perm`.* TO 'dbine_perm_r'; GRANT 'dbine_perm_r' TO 'dbine_perm'@'%'; SET DEFAULT ROLE ALL TO 'dbine_perm'@'%';
-- line 107
CREATE only on a database pattern;
-- line 138
CREATE USER 'dbine_perm'@'%' IDENTIFIED BY 'Pw_12345!x'; CREATE ROLE dbine_perm_r; GRANT PROCESS, CONNECTION ADMIN ON *.* TO dbine_perm_r; GRANT DROP ON `dbine\_perm`.* TO dbine_perm_r; GRANT dbine_perm_r TO 'dbine_perm'@'%'; SET DEFAULT ROLE dbine_perm_r FOR 'dbine_perm'@'%';
-- line 184
CREATE USER 'dbine_perm'@'%' IDENTIFIED BY 'Pw_12345!x'; CREATE ROLE 'dbine_perm_r'; GRANT PROCESS, BACKUP_ADMIN ON *.* TO 'dbine_perm_r'; GRANT CREATE, DROP ON `dbine_perm`.* TO 'dbine_perm_r'; GRANT 'dbine_perm_r' TO 'dbine_perm'@'%'; SET DEFAULT ROLE ALL TO 'dbine_perm'@'%';
-- line 225
CREATE USER 'dbine_perm'@'%' IDENTIFIED BY 'Pw_12345!x' DEFAULT ROLE 'db_admin';

-- source: crates/drivers/mysql/tests/processes.rs
-- line 72
CREATE DATABASE IF NOT EXISTS dbine_processes;
-- line 77
CREATE TABLE IF NOT EXISTS dbine_processes.t (id INT PRIMARY KEY, v INT);

-- source: crates/drivers/mysql/tests/properties.rs
-- line 155
CREATE PLACEMENT POLICY IF NOT EXISTS dbine_props_p FOLLOWERS = 1;

-- source: crates/drivers/mysql/tests/read_only.rs
-- line 82
CREATE TABLE ti (id INT PRIMARY KEY, name VARCHAR(20), f FLOAT, dt DATETIME(3), d DATE, t TIME(2), b VARBINARY(8), m DECIMAL(10,2), u BIGINT UNSIGNED, j JSON) ENGINE=InnoDB;
         INSERT INTO ti VALUES (1, 'a', 1.1, '2024-03-09 13:05:07.120', '2024-03-09', '-26:03:04.5', x'CAFE', 1.50, 18446744073709551615, '{"k": 1}'),
                               (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL), (3, 'c', -0.5, '2000-01-01 00:00:00', '1999-12-31', '00:00:00', x'', 0, 0, '[]');
         CREATE TABLE tm (id INT PRIMARY KEY) ENGINE=MyISAM;
         INSERT INTO tm VALUES (1);
-- line 91
CREATE FUNCTION wi() RETURNS INT DETERMINISTIC MODIFIES SQL DATA BEGIN INSERT INTO ti (id) VALUES (100); RETURN 1; END;
-- line 92
CREATE FUNCTION wm() RETURNS INT DETERMINISTIC MODIFIES SQL DATA BEGIN INSERT INTO tm VALUES (100); RETURN 1; END;
-- line 93
CREATE FUNCTION wt() RETURNS INT DETERMINISTIC MODIFIES SQL DATA BEGIN CREATE TEMPORARY TABLE IF NOT EXISTS tt (a INT); INSERT INTO tt VALUES (1); RETURN 1; END;
-- line 134
INSERT INTO ti (id) VALUES (50);
-- line 135
CREATE TABLE x (a INT);
-- line 195
INSERT INTO ti (id) VALUES (10); DELETE FROM ti WHERE id = 10;
-- line 252
INSERT INTO ti (id) VALUES (12); DELETE FROM ti WHERE id = 12;
-- line 298
INSERT INTO ti (id) VALUES (11);

-- source: crates/drivers/mysql/tests/references.rs
-- line 112
CREATE DATABASE FMT_db;
-- line 114
create database;
-- line 136
CREATE TABLE FMT_other.items (id INT PRIMARY KEY, nombre VARCHAR(20));
-- line 137
CREATE TABLE clientes (id INT PRIMARY KEY, nombre VARCHAR(20));
-- line 138
CREATE TABLE pedidos (id INT PRIMARY KEY, cliente_id INT, CONSTRAINT fk_pedidos_clientes FOREIGN KEY (cliente_id) REFERENCES clientes (id));
-- line 141
CREATE TABLE bitacora (id INT);
-- line 142
CREATE VIEW v_otra AS SELECT i.id, c.nombre FROM FMT_other.items i JOIN clientes c ON c.id = i.id;
-- line 146
CREATE FUNCTION f_doble(x INT) RETURNS INT DETERMINISTIC RETURN x * 2;
-- line 147
CREATE VIEW v_pedidos AS SELECT p.id, c.nombre, f_doble(p.id) AS doble FROM pedidos p JOIN clientes c ON c.id = p.cliente_id;
-- line 151
CREATE PROCEDURE p_alta() BEGIN INSERT INTO pedidos (id, cliente_id) SELECT id, id FROM clientes; SELECT f_doble(id) FROM FMT_other.items; END;
-- line 155
CREATE TRIGGER tg_pedidos AFTER INSERT ON pedidos FOR EACH ROW INSERT INTO bitacora VALUES (NEW.id);
-- line 161
CREATE VIEW v_pedidos AS SELECT p.id, c.nombre FROM pedidos p JOIN clientes c ON c.id = p.cliente_id;
-- line 175
CREATE TABLE lineas (id INT PRIMARY KEY, item_id INT, CONSTRAINT fk_lineas_items FOREIGN KEY (item_id) REFERENCES FMT_other.items (id));
-- line 358
CREATE TABLE remota (id INT PRIMARY KEY, nombre VARCHAR(20)) ENGINE=FEDERATED CONNECTION='mysql://FMT_user:FMT_pass@127.0.0.1:3306/FMT_other/items';

-- source: crates/drivers/mysql/tests/rename.rs
-- line 223
CREATE DATABASE dbine_rename;
-- line 230
CREATE TABLE t (id INT PRIMARY KEY, pepe VARCHAR(20) NOT NULL DEFAULT 'x' COMMENT 'el nombre'FMT_check);
-- line 232
CREATE INDEX ix_pepe ON t (pepe);
-- line 233
CREATE TABLE t2 (id INT PRIMARY KEY, t_id INT, CONSTRAINT fk_t2_t FOREIGN KEY (t_id) REFERENCES t (id));
-- line 234
CREATE TABLE t3 (id INT PRIMARY KEY, pepe VARCHAR(20));
-- line 235
INSERT INTO t VALUES (1, 'a');
-- line 236
INSERT INTO t2 VALUES (1, 1);
-- line 237
INSERT INTO t3 VALUES (1, 'otra');
-- line 238
CREATE VIEW v AS SELECT id, pepe FROM t;
-- line 244
CREATE PROCEDURE p_lee() BEGIN SELECT pepe FROM t WHERE id = 1; END;
-- line 245
CREATE PROCEDURE p_dyn() BEGIN SET @q = 'SELECT pepe FROM t'; PREPARE st FROM @q; EXECUTE st; DEALLOCATE PREPARE st; END;
-- line 246
CREATE PROCEDURE p_otra() BEGIN SELECT pepe FROM t3 WHERE id = 1; END;

-- source: crates/drivers/mysql/tests/rename_database.rs
-- line 145
CREATE DATABASE dbine_dbren CHARACTER SET latin1 COLLATE latin1_spanish_ci;
-- line 145
CREATE DATABASE dbine_dbren;
-- line 146
CREATE TABLE dbine_dbren.clientes (id INT PRIMARY KEY, nombre VARCHAR(20) NOT NULL);
-- line 148
CREATE TABLE dbine_dbren.pedidos (id INT PRIMARY KEY, cliente_id INT NOT NULL, total INT NOT NULL, CONSTRAINT fk_pedidos_clientes FOREIGN KEY (cliente_id) REFERENCES dbine_dbren.clientes (id));
-- line 150
INSERT INTO dbine_dbren.clientes VALUES (1, 'Ana'), (2, 'Beto');
-- line 151
INSERT INTO dbine_dbren.pedidos VALUES (10, 1, 100), (11, 1, 50), (12, 2, 7);
-- line 152
CREATE VIEW dbine_dbren.v_pedidos AS SELECT c.nombre, p.total FROM dbine_dbren.pedidos p JOIN dbine_dbren.clientes c ON c.id = p.cliente_id;
-- line 153
CREATE VIEW dbine_dbren.v_resumen AS SELECT nombre, SUM(total) AS total FROM dbine_dbren.v_pedidos GROUP BY nombre;
-- line 157
CREATE FUNCTION dbine_dbren.f_doble(x INT) RETURNS INT DETERMINISTIC RETURN x * 2;
-- line 158
CREATE PROCEDURE dbine_dbren.p_total() BEGIN SELECT SUM(total) FROM dbine_dbren.pedidos; END;
-- line 159
CREATE TRIGGER dbine_dbren.tr_pedidos BEFORE INSERT ON dbine_dbren.pedidos FOR EACH ROW SET NEW.total = f_doble(NEW.total);
-- line 249
INSERT INTO pedidos VALUES (21, 2, 4);
-- line 313
CREATE EVENT dbine_OLD.ev_limpia ON SCHEDULE EVERY 1 DAY DISABLE DO DELETE FROM dbine_OLD.pedidos WHERE total < 0;
-- line 332
CREATE DATABASE dbine_dbren_centinela;
-- line 413
CREATE PROCEDURE dbine_dbren.p_ora AS BEGIN SELECT 1 FROM DUAL; END;
-- line 510
CREATE SEQUENCE dbine_OLD.s_pedidos;

-- source: crates/drivers/mysql/tests/scheduler.rs
-- line 303
CREATE DATABASE dbine_test_sched_db;
-- line 304
CREATE DATABASE dbine_test_sched_db2;
-- line 305
CREATE TABLE dbine_test_sched_db.t (a INT);
-- line 361
INSERT INTO t VALUES (1);
-- line 398
INSERT INTO t VALUES (1);
-- line 407
INSERT INTO t VALUES (1);
-- line 427
CREATE EVENT dbine_test_sched_db.dbine_test_sched_taken ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' DISABLE DO SELECT 1;
-- line 509
INSERT INTO t VALUES (2);INSERT INTO t VALUES (3);
-- line 545
ALTER EVENT `FMT_sdb`.`FMT_x` COMMENT 'from elsewhere';
-- line 566
INSERT INTO t VALUES (9); DELETE FROM t;
-- line 610
INSERT INTO dbine_test_sched_db.t VALUES (42);
-- line 649
CREATE USER 'dbine_test_sched_login'@'%' IDENTIFIED BY 'Dbine_test_1';
-- line 652
CREATE USER 'dbine_test_sched_other'@'%' IDENTIFIED BY 'Dbine_test_1';
-- line 656
CREATE DEFINER = 'dbine_test_sched_other'@'%' EVENT dbine_test_sched_db.dbine_test_sched_others ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' DISABLE DO SELECT 1;
-- line 666
CREATE EVENT dbine_test_sched_db.dbine_test_sched_own ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' DISABLE DO SELECT 1;
-- line 751
INSERT INTO dbine_test_sched_missing VALUES (1);
-- line 869
CREATE DATABASE dbine_test_sched_db;
-- line 873
CREATE TABLE dbine_test_sched_db.FMT_t (k INT, v INT) DUPLICATE KEY(k) DISTRIBUTED BY HASH(k) BUCKETS 1 PROPERTIES ('replication_num'='1');
-- line 904
INSERT INTO dst SELECT * FROM src;
-- line 912
INSERT INTO dst SELECT * FROM src;
-- line 978
INSERT INTO dbine_test_sched_missing SELECT * FROM src;
-- line 982
INSERT INTO dst SELECT * FROM src;
-- line 985
INSERT INTO dst SELECT * FROM src; DELETE FROM dst WHERE k > 0;
-- line 1007
INSERT INTO dbine_test_sched_db.dst SELECT * FROM dbine_test_sched_db.src;
-- line 1069
INSERT INTO dst SELECT * FROM S3('uri'='s3://b/p/*.csv', 'format'='csv');
-- line 1081
CREATE MATERIALIZED VIEW dbine_test_sched_db.dbine_test_sched_mv BUILD DEFERRED REFRESH AUTO ON MANUAL DISTRIBUTED BY RANDOM BUCKETS 1 PROPERTIES ('replication_num'='1') AS SELECT k, SUM(v) AS s FROM dbine_test_sched_db.src GROUP BY k;
-- line 1237
CREATE USER 'dbine_test_sched_owner'@'%' IDENTIFIED BY 'dbine_Pw_1';
-- line 1247
CREATE JOB dbine_test_sched_owned ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' DO INSERT INTO dbine_test_sched_db.dst SELECT * FROM dbine_test_sched_db.src;
-- line 1321
CREATE DATABASE dbine_test_sched_db;
-- line 1325
CREATE TABLE dbine_test_sched_db.FMT_t (k INT, v INT) DUPLICATE KEY(k) DISTRIBUTED BY HASH(k) BUCKETS 1 PROPERTIES ('replication_num'='1');
-- line 1354
INSERT INTO dst SELECT * FROM src;
-- line 1365
INSERT INTO dst SELECT * FROM src;
-- line 1375
ALTER TASK `dbine_test_sched_task` FMT_verb;
-- line 1433
INSERT INTO dbine_test_sched_missing SELECT * FROM src;
-- line 1436
INSERT INTO dst SELECT * FROM src;
-- line 1438
INSERT INTO dst SELECT * FROM src; TRUNCATE TABLE dst;
-- line 1445
INSERT INTO dbine_test_sched_db.src VALUES (1, 1);
-- line 1451
INSERT INTO dst SELECT * FROM src;
-- line 1470
INSERT INTO dbine_test_sched_missing SELECT * FROM src;
-- line 1498
CREATE MATERIALIZED VIEW dbine_test_sched_db.dbine_test_sched_mv DISTRIBUTED BY HASH(k) BUCKETS 1 REFRESH MANUAL PROPERTIES ('replication_num'='1') AS SELECT k, SUM(v) AS s FROM dbine_test_sched_db.src GROUP BY k;

-- source: crates/drivers/mysql/tests/script.rs
-- line 88
CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a VARCHAR(4), b INT);
INSERT INTO t (a, b) VALUES ('x;y', 1), ('it\'s', 2); -- two rows; ok
UPDATE t SET b = b + 1 WHERE id > 0;

-- source: crates/drivers/mysql/tests/security.rs
-- line 52
CREATE TABLE facturas (id int PRIMARY KEY, total decimal(10,2));
-- line 359
CREATE DATABASE dbine_sec;
-- line 587
CREATE TABLE facturas (id int, total decimal(10,2)) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ('replication_num' = '1');
-- line 626
CREATE TABLE facturas (id int, total decimal(10,2));
-- line 701
CREATE ROLE FMT_bare;
-- line 754
CREATE DATABASE dbine_privs;
-- line 755
CREATE TABLE dbine_privs.t (id int PRIMARY KEY);
-- line 756
CREATE VIEW dbine_privs.v AS SELECT id FROM dbine_privs.t;
-- line 757
CREATE PROCEDURE dbine_privs.p() SELECT 1;
-- line 758
CREATE FUNCTION dbine_privs.f() RETURNS int DETERMINISTIC RETURN 1;
-- line 806
CREATE DATABASE dbine_privs;
-- line 807
CREATE TABLE dbine_privs.t (id int PRIMARY KEY);
-- line 808
CREATE VIEW dbine_privs.v AS SELECT id FROM dbine_privs.t;
-- line 840
CREATE DATABASE dbine_privs;
-- line 854
CREATE DATABASE dbine_privs;
-- line 855
CREATE TABLE dbine_privs.t (id int) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ('replication_num' = '1');
-- line 856
CREATE VIEW dbine_privs.v AS SELECT id FROM dbine_privs.t;
-- line 857
CREATE MATERIALIZED VIEW dbine_privs.mv DISTRIBUTED BY HASH(id) BUCKETS 1 REFRESH MANUAL PROPERTIES ('replication_num' = '1') AS SELECT id FROM dbine_privs.t;
-- line 872
CREATE DATABASE dbine_privs;

-- source: crates/drivers/mysql/tests/sort.rs
-- line 74
CREATE DATABASE IF NOT EXISTS dbine_sort;
-- line 78
CREATE TABLE dbine_sort.t (id int PRIMARY KEY, `Grupo Mixto` varchar(10), `Valor` int);
-- line 81
INSERT INTO dbine_sort.t VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/mysql/tests/spatial.rs
-- line 60
CREATE DATABASE IF NOT EXISTS dbine_spatial;
-- line 62
CREATE TABLE dbine_spatial.zonas (id int PRIMARY KEY, nombre varchar(40), lugar POINT, zona GEOMETRY);
-- line 66
INSERT INTO dbine_spatial.zonas VALUES (1, 'Obelisco', ST_GeomFromText('POINT(-58.3816 -34.6037)', 4326FMT_axis), ST_GeomFromText('POLYGON((FMT_x))', 4326FMT_axis));

-- source: crates/drivers/mysql/tests/statement_eta.rs
-- line 115
CREATE DATABASE FMT_db;
-- line 148
CREATE TABLE FMT_db.t (id INT PRIMARY KEY, v VARCHAR(200)) ENGINE=InnoDB;
-- line 155
INSERT INTO FMT_db.t (id, v) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400000)
             SELECT i, REPEAT('x', 150) FROM n;
-- line 168
ALTER TABLE FMT_db.t ENGINE=InnoDB, ALGORITHM=INPLACE;
-- line 170
ALTER TABLE FMT_db.t ENGINE=InnoDB, ALGORITHM=COPY;

-- source: crates/drivers/mysql/tests/stats.rs
-- line 62
CREATE TABLE clientes (id int PRIMARY KEY, nombre varchar(20)) ENGINE = InnoDB;
-- line 63
INSERT INTO clientes (id, nombre) WITH RECURSIVE g(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM g WHERE n < 500) SELECT n, 'c' FROM g;
-- line 64
CREATE VIEW v_clientes AS SELECT * FROM clientes;
-- line 65
CREATE PROCEDURE limpiar() COMMENT 'Limpia' SELECT 1;
-- line 66
CREATE FUNCTION doble(x int) RETURNS int DETERMINISTIC COMMENT 'El doble' RETURN x * 2;
-- line 74
CREATE SEQUENCE seq_pedidos COMMENT = 'Números de pedido';

-- source: crates/drivers/mysql/tests/transfer.rs
-- line 100
CREATE DATABASE IF NOT EXISTS FMT_db;
-- line 254
CREATE TABLE src FMT_x;
-- line 271
INSERT INTO src VALUES (0, -128, 65535, -2147483648, -9223372036854775808, 18446744073709551615,
            '-1234567890123456789012345678.0123456789', 0.1, 1e300, 'ab', 'tab\there\nnew \\ back ñ 🦀', '\\N',
            X'00FF0A09', X'5C00', X'0001', '2024-02-29', '-838:59:59.000000', '9999-12-31 23:59:59.999999',
            '2038-01-19 03:14:07.999999', 2155, '{"a": [1, "x"]}', b'1010101010', 'b c', 'x,y',
            UNHEX('0F8FAD5BD9CB469FA16570867728950E'), ST_GeomFromText('POINT(1 2)')),
            (7, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
             NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
            (8, 0, 0, 0, 0, 0, '0', -0.5, 2.2250738585072014e-308, '', '', '', X'00000000', X'', X'', '1000-01-01',
             '25:00:00.5', '1000-01-01 00:00:00', '1970-01-01 00:00:01', 1901, '[]', b'0', 'a', '', X'00000000000000000000000000000000', ST_GeomFromText('LINESTRING(0 0, 1 1, 2 5)'));
-- line 287
INSERT INTO src (id, bl, t) VALUES (9, UNHEX(REPEAT('00FF5C0A090D', 873814)), REPEAT('ñ\\\t', 100000));
-- line 345
CREATE TABLE dst FMT_x;
-- line 368
CREATE TABLE big FMT_create;
-- line 369
CREATE TABLE big_dst FMT_create;
-- line 401
CREATE TABLE d10 (n INT)FMT_ddl;
-- line 404
INSERT INTO d10 VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9);
-- line 414
INSERT INTO big SELECT FMT_expr FROM (SELECT a.n + 10*b.n + 100*c.n + 1000*d.n + 10000*e.n + 100000*FMT_k AS x
                 FROM d10 a, d10 b, d10 c, d10 d, d10 e) q;
-- line 549
CREATE TABLE fails (id INT PRIMARY KEY, v VARCHAR(3) CHARACTER SET utf8mb3 NOT NULL);
-- line 656
CREATE TABLE cancels (id INT PRIMARY KEY, v VARCHAR(100));
-- line 705
CREATE TABLE FMT_t (id INT PRIMARY KEY, f FLOAT, d DOUBLE);
-- line 709
INSERT INTO fl VALUES (1, 3.4028234663852886e38, 1.7976931348623157e308), (2, -3.4028234663852886e38, -1.7976931348623157e308), (3, 0.1, 0.1), (4, 1.1754943508222875e-38, 5e-324);
-- line 736
CREATE TABLE FMT_t (id INT PRIMARY KEY, b LONGBLOB, t LONGTEXT);
-- line 740
INSERT INTO bigb VALUES (1, REPEAT(UNHEX('00FF5C0A'), 3000000), NULL), (2, NULL, REPEAT('ñ\\x\t', 2400000));
-- line 760
CREATE TABLE FMT_t (id INT PRIMARY KEY, FMT_x);
-- line 769
INSERT INTO wide VALUES (1, FMT_x);
-- line 861
CREATE TABLE FMT_t (ts TIMESTAMP(3) TIME INDEX, k INT, i BIGINT, u BIGINT UNSIGNED, f DOUBLE, s STRING, b BOOLEAN, PRIMARY KEY (k));
-- line 865
INSERT INTO src VALUES
         (1, -128, -9223372036854775808, 170141183460469231731687303715884105727, '-1234567890123456789012345678.0123456789',
          0.1, 1e300, true, 'ab', 'tab\there\nnew \\ back ñ 🦀', '\\N', X'00FF0A095C', '2024-02-29',
          '2024-02-29 13:14:15', parse_json('{"a": [1, "x"]}')),
         (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
         (3, 0, 0, 0, 0, -0.5, 0, false, '', '', '', X'', '0001-01-01', '0001-01-01 00:00:00', parse_json('[]'));
-- line 877
INSERT INTO src (id, vb) VALUES (4, to_binary(repeat('00FF5C0A090D', 174762), 'hex'));
-- line 944
CREATE TABLE FMT_t (ts TIMESTAMP(3) TIME INDEX, k INT, i BIGINT, u BIGINT UNSIGNED, f DOUBLE, s STRING, b BOOLEAN, PRIMARY KEY (k));
-- line 948
INSERT INTO src VALUES ('2024-01-01 00:00:00.123', 1, -9223372036854775808, 18446744073709551615, 0.1,
         'tab\there ñ \\ it''s', true), ('2024-01-01 00:00:01', 2, NULL, NULL, NULL, NULL, NULL);
-- line 982
CREATE TABLE dbine_transfer_rt (title TEXT, n INT, price FLOAT);
-- line 993
INSERT INTO dbine_transfer_rt (id, title, n, price) VALUES (1, 'doc 0', 0, 1.5), (2, 'doc 1', 1, 1.5), (3, 'doc 2', 2, 1.5);

-- source: crates/drivers/mysql/tests/vector_search.rs
-- line 179
INSERT INTO items (id, cat, v, w) VALUES (1, 'a', STRING_TO_VECTOR('[1,0,0]'), STRING_TO_VECTOR('[1,0,0]')), (2, 'b', STRING_TO_VECTOR('[0,1,0]'), STRING_TO_VECTOR('[0,1,0]')), (3, 'a', STRING_TO_VECTOR('[0.9,0.1,0]'), STRING_TO_VECTOR('[0.9,0.1,0]')), (4, 'a', STRING_TO_VECTOR('[0,0,1]'), NULL);
-- line 260
CREATE DATABASE dbine_e2e_vsearch;
-- line 297
CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3), w VECTOR(3));
-- line 337
CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, w VECTOR(3), VECTOR INDEX iv (v) DISTANCE=cosine);
-- line 339
CREATE TABLE many (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, VECTOR INDEX mv (v));
-- line 340
INSERT INTO many WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) SELECT i, IF(i % 50 = 0, 'b', 'a'), VEC_FromText(CONCAT('[', COS(i * 0.02), ',', SIN(i * 0.02), ',', (i % 7) * 0.05, ']')) FROM n;
-- line 415
CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3), w VECTOR(3));
-- line 435
CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, w VECTOR(3), VECTOR INDEX iv (v) WITH (distance=l2, type=hnsw, lib=vsag));
-- line 459
CREATE TABLE items (id int PRIMARY KEY, cat varchar(10), v VECTOR(3) NOT NULL, w VECTOR(3), VECTOR INDEX iv (v) INDEX_OPTIONS '{"index_type":"HNSW_FLAT","metric_type":"DOT_PRODUCT"}');
-- line 479
CREATE TABLE items (id INT NOT NULL, cat VARCHAR(10), v ARRAY<FLOAT> NOT NULL, w ARRAY<FLOAT> NULL, FMT_index) DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ("replication_num" = "1");
-- line 561
CREATE TABLE items (id INT, cat VARCHAR, v VECTOR(3) NOT NULL, w VECTOR(3) NULL, VECTOR INDEX iv (v) distance='cosine,l2,l1');
-- line 581
CREATE TABLE items (ts TIMESTAMP TIME INDEX DEFAULT '2024-01-01 00:00:00', `id` INT PRIMARY KEY, cat STRING, v VECTOR(3) VECTOR INDEX WITH(metric = 'l2sq'), w VECTOR(3));
-- line 626
CREATE TABLE FMT_table (title text, cat string, v float_vector knn_type='hnsw' knn_dims='3' hnsw_similarity='L2');
-- line 631
INSERT INTO FMT_table (id, title, cat, v) VALUES (1, 'red shoes', 'a', (1,0,0)), (2, 'blue hat', 'b', (0,1,0)), (3, 'red hat', 'a', (0.9,0.1,0)), (4, 'green cup', 'a', (0,0,1));
-- line 654
CREATE TABLE FMT_text_table (title text, v float_vector knn_type='hnsw' hnsw_similarity='l2' model_name='sentence-transformers/all-MiniLM-L6-v2' from='title');
-- line 659
INSERT INTO FMT_text_table (id, title) VALUES (1, 'red running shoes'), (2, 'blue winter hat'), (3, 'green tea cup');

-- source: crates/drivers/mysql/tests/vectors.rs
-- line 435
CREATE DATABASE dbine_vec_agg;
-- line 1168
CREATE VECTOR INDEX `iv` ON `vec_items` (`v`) M=8 DISTANCE=cosine;
-- line 1278
CREATE VECTOR INDEX `iv` ON `vec_items` ((VEC_COSINE_DISTANCE(`v`))) USING HNSW;
-- line 1286
ALTER TABLE vec_items SET TIFLASH REPLICA 1;
-- line 1307
CREATE VECTOR INDEX `iv` ON `vec_items` (`v`) WITH (distance=L2, type=hnsw, lib=vsag;
-- line 1394
CREATE VECTOR INDEX `iv` ON `vec_items`(`v`);
-- line 1423
CREATE DATABASE dbine_vec_agg;
-- line 1430
CREATE TABLE agg_items (id INT NOT NULL, n BIGINT SUM DEFAULT "0", v ARRAY<FLOAT> REPLACE NOT NULL) AGGREGATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1 PROPERTIES ("replication_num" = "1");


-- source: valid SQL the parser doesn't read (review of the syntax check)
SELECT a, count(*) FROM t GROUP BY a WITH ROLLUP;
UPDATE t1, t2 SET t1.a = t2.a WHERE t1.id = t2.id;
SELECT a FROM t INTO OUTFILE '/tmp/a.csv';
SELECT * FROM t LOCK IN SHARE MODE;
SELECT * FROM t AS OF TIMESTAMP '2020-01-01 00:00:00';
SELECT * FROM t FOR SYSTEM_TIME AS OF TIMESTAMP '2020-01-01 00:00:00';
INSERT INTO t WITH LABEL l1 SELECT * FROM u;
SELECT SQL_CALC_FOUND_ROWS * FROM t;
SELECT * FROM t FORCE INDEX (i);
SELECT * FROM t USE INDEX (i) WHERE a = 1;
SELECT * FROM t PARTITION (p0);
INSERT IGNORE INTO t VALUES (1);
INSERT INTO t SET a = 1;
INSERT INTO t VALUES (1) AS new ON DUPLICATE KEY UPDATE a = new.a;
SELECT * FROM t LIMIT 5, 10;
DELETE t1 FROM t1 JOIN t2 ON t1.id = t2.id;
DELETE FROM t ORDER BY a LIMIT 1;
UPDATE t SET a = 1 ORDER BY b LIMIT 2;
SELECT a FROM t WHERE MATCH (a) AGAINST ('x' IN BOOLEAN MODE);
SELECT * FROM t STRAIGHT_JOIN u ON t.a = u.a;
SELECT HIGH_PRIORITY a FROM t;
SELECT a INTO @x FROM t LIMIT 1;
SELECT CAST(a AS UNSIGNED), CONVERT(a USING utf8mb4) FROM t;
SELECT _utf8mb4'x' COLLATE utf8mb4_bin;
SELECT DATE_ADD(d, INTERVAL 1 DAY) FROM t;
SELECT * FROM t WHERE a <=> NULL;
SELECT j->'$.a', j->>'$.a' FROM t;
SELECT * FROM t FOR UPDATE NOWAIT;
SELECT * FROM t FOR SHARE SKIP LOCKED;
SELECT GROUP_CONCAT(a ORDER BY a SEPARATOR ',') FROM t;
UPDATE LOW_PRIORITY IGNORE t SET a = 1;
SELECT a FROM t WHERE a = b'1' OR a = x'1F' OR a = 0x1F;
SELECT * FROM t1 NATURAL LEFT JOIN t2;
SELECT a, row_number() OVER w FROM t WINDOW w AS (ORDER BY a);
