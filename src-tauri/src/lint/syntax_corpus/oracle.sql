-- source: crates/drivers/oracle/tests/backup.rs
-- line 67
CREATE USER DBINE_BK_SRC NO AUTHENTICATION QUOTA UNLIMITED ON USERS
/
-- line 72
CREATE TABLE DBINE_BK_SRC.T (ID NUMBER PRIMARY KEY, V VARCHAR2(10))
/
-- line 75
INSERT INTO DBINE_BK_SRC.T VALUES (1, 'uno')
/
-- line 76
INSERT INTO DBINE_BK_SRC.T VALUES (2, 'dos')
/

-- source: crates/drivers/oracle/tests/blocking.rs
-- line 57
CREATE TABLE dbine_lock (id NUMBER PRIMARY KEY, v NUMBER)
/
-- line 61
INSERT INTO dbine_lock VALUES (1, 0)
/

-- source: crates/drivers/oracle/tests/compare.rs
-- line 53
CREATE TYPE t_punto AS OBJECT (x NUMBER, y NUMBER, MEMBER FUNCTION norma RETURN NUMBER);
/
CREATE TYPE BODY t_punto AS
  MEMBER FUNCTION norma RETURN NUMBER IS
  BEGIN
    RETURN SQRT(x * x + y * y);
  END;
END;
/
CREATE TYPE t_puntos AS TABLE OF t_punto;
/
CREATE TYPE t_tags AS VARRAY(10) OF VARCHAR2(30);
/
CREATE SEQUENCE seq_folio START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE docs (
    id NUMBER NOT NULL CONSTRAINT pk_docs PRIMARY KEY,
    codigo VARCHAR2(20) NOT NULL,
    titulo VARCHAR2(200) NOT NULL,
    fecha DATE NOT NULL,
    estado VARCHAR2(10),
    CONSTRAINT ck_docs_fecha CHECK (fecha >= DATE '2000-01-01'),
    CHECK (estado IN ('A', 'B'))
);
CREATE INDEX ix_docs_titulo ON docs (UPPER(titulo));
CREATE BITMAP INDEX ix_docs_estado ON docs (estado);
CREATE INDEX ix_docs_codigo ON docs (codigo, fecha) REVERSE COMPRESS 1 INVISIBLE;
CREATE SYNONYM syn_docs FOR docs;
CREATE TABLE ventas (id NUMBER NOT NULL, fecha DATE NOT NULL, monto NUMBER)
  PARTITION BY RANGE (fecha) (PARTITION p2024 VALUES LESS THAN (DATE '2025-01-01'), PARTITION pmax VALUES LESS THAN (MAXVALUE));
CREATE INDEX ix_ventas_fecha ON ventas (fecha) LOCAL;
CREATE INDEX ix_ventas_id ON ventas (id) GLOBAL PARTITION BY HASH (id) PARTITIONS 4;
CREATE INDEX ix_ventas_monto ON ventas (monto)
  GLOBAL PARTITION BY RANGE (monto) (PARTITION pm1 VALUES LESS THAN (1000), PARTITION pm2 VALUES LESS THAN (MAXVALUE));
/
-- line 89
CREATE TYPE t_punto AS OBJECT (x NUMBER, y NUMBER);
/
CREATE SEQUENCE seq_folio START WITH 1;
CREATE SEQUENCE seq_extra;
CREATE TABLE docs (
    id NUMBER NOT NULL CONSTRAINT pk_docs PRIMARY KEY,
    codigo VARCHAR2(20) NOT NULL,
    titulo VARCHAR2(200) NOT NULL,
    fecha DATE NOT NULL,
    estado VARCHAR2(10),
    CONSTRAINT ck_docs_fecha CHECK (fecha >= DATE '1990-01-01')
);
CREATE INDEX ix_docs_titulo ON docs (titulo);
CREATE INDEX ix_docs_estado ON docs (estado);
CREATE INDEX ix_docs_codigo ON docs (codigo, fecha);
CREATE TABLE ventas (id NUMBER NOT NULL, fecha DATE NOT NULL, monto NUMBER)
  PARTITION BY RANGE (fecha) (PARTITION p2024 VALUES LESS THAN (DATE '2025-01-01'), PARTITION pmax VALUES LESS THAN (MAXVALUE));
CREATE INDEX ix_ventas_fecha ON ventas (fecha);
CREATE INDEX ix_ventas_id ON ventas (id);
/
-- line 342
CREATE OR REPLACE SYNONYM "SYN_DOCS" FOR "DOCS";
/
-- line 444
CREATE TABLE padres (id NUMBER CONSTRAINT pk_padres PRIMARY KEY, nombre VARCHAR2(50));
CREATE TABLE cat (id NUMBER CONSTRAINT pk_cat PRIMARY KEY);
CREATE TABLE hijos (
    id NUMBER CONSTRAINT pk_hijos PRIMARY KEY,
    padre_id NUMBER CONSTRAINT fk_hijos_padre REFERENCES padres (id),
    nota VARCHAR2(50),
    obs VARCHAR2(50),
    monto NUMBER,
    CONSTRAINT ck_hijos_monto CHECK (monto >= 0),
    CHECK (nota <> 'x')
);
CREATE INDEX ix_hijos_nota ON hijos (nota);
CREATE INDEX ix_hijos_monto ON hijos (monto);
CREATE TABLE refs (
    id NUMBER CONSTRAINT pk_refs PRIMARY KEY,
    padre_id NUMBER CONSTRAINT fk_refs_padre REFERENCES padres (id),
    hijo_id NUMBER CONSTRAINT fk_refs_hijo REFERENCES hijos (id),
    cat_id NUMBER REFERENCES cat (id)
);
CREATE SEQUENCE seq_drop;
CREATE TYPE t_drop AS OBJECT (a NUMBER);
/
CREATE SYNONYM syn_hijos FOR hijos;
CREATE FUNCTION f_doble (p NUMBER) RETURN NUMBER IS BEGIN RETURN p * 2; END;
/
CREATE PROCEDURE p_hola IS BEGIN NULL; END;
/
CREATE TRIGGER tg_hijos BEFORE INSERT ON hijos FOR EACH ROW BEGIN :NEW.monto := f_doble(:NEW.monto); END;
/
CREATE VIEW v_hijos AS SELECT id, f_doble(monto) AS m FROM hijos;
CREATE VIEW v_hijos2 AS SELECT id FROM v_hijos;
CREATE MATERIALIZED VIEW mv_cat AS SELECT id FROM cat;
/

-- source: crates/drivers/oracle/tests/data_script.rs
-- line 99
ALTER SESSION SET NLS_DATE_FORMAT = 'DD-MON-RR'
/
-- line 102
ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'DD-MON-RR HH.MI.SSXFF AM'
/
-- line 107
CREATE TABLE DBINE_DATA_SRC (
            ID NUMBER PRIMARY KEY, R RAW(16), BL BLOB, D DATE, TS TIMESTAMP(6),
            TZ TIMESTAMP(6) WITH TIME ZONE, IDS INTERVAL DAY(3) TO SECOND(6),
            IYM INTERVAL YEAR(3) TO MONTH, BIG BLOB, LONG_TXT CLOB
        )
/
-- line 116
INSERT INTO DBINE_DATA_SRC VALUES (1, HEXTORAW('00FF27'), TO_BLOB(HEXTORAW('DEADBEEF')),
            TO_DATE('2024-01-02 03:04:05', 'YYYY-MM-DD HH24:MI:SS'),
            TIMESTAMP '2024-01-02 03:04:05.123456', TIMESTAMP '2024-01-02 03:04:05.5 +05:30',
            INTERVAL '-1 02:03:04.5' DAY TO SECOND, INTERVAL '-1-2' YEAR TO MONTH, NULL, NULL)
/
-- line 124
INSERT INTO DBINE_DATA_SRC VALUES (2, NULL, NULL, NULL, NULL, NULL,
            INTERVAL '3 00:00:01' DAY TO SECOND, INTERVAL '2-0' YEAR TO MONTH, NULL, NULL)
/
-- line 149
CREATE TABLE DBINE_DATA_DST AS SELECT * FROM DBINE_DATA_SRC WHERE 1 = 0
/

-- source: crates/drivers/oracle/tests/dependents.rs
-- line 59
CREATE TABLE dept (id NUMBER PRIMARY KEY, name VARCHAR2(30))
/
-- line 60
CREATE TABLE emp (id NUMBER PRIMARY KEY, dept_id NUMBER CONSTRAINT fk_emp_dept REFERENCES dept (id), name VARCHAR2(30) NOT NULL, salary NUMBER CONSTRAINT ck_salary CHECK (salary > 0))
/
-- line 61
CREATE INDEX ix_emp_name ON emp (name)
/
-- line 62
CREATE SEQUENCE emp_seq
/
-- line 63
CREATE OR REPLACE TYPE t_addr AS OBJECT (street VARCHAR2(30))
/
-- line 64
CREATE TABLE cust (id NUMBER PRIMARY KEY, addr t_addr)
/
-- line 65
CREATE VIEW v_emp AS
SELECT e.id, e.name, d.name AS dname
  FROM emp e
  JOIN dept d ON d.id = e.dept_id
/
-- line 66
CREATE VIEW v_of_view AS SELECT id FROM v_emp
/
-- line 67
CREATE VIEW v_salary AS SELECT id, salary FROM emp
/
-- line 68
CREATE OR REPLACE FUNCTION f_count RETURN NUMBER IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM v_emp;
  RETURN n;
END f_count;
/
-- line 69
CREATE OR REPLACE PROCEDURE p_static IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM emp;
END p_static;
/
-- line 70
CREATE OR REPLACE PROCEDURE p_dynamic IS
BEGIN
  EXECUTE IMMEDIATE 'SELECT COUNT(*) FROM emp';
END p_dynamic;
/
-- line 71
CREATE OR REPLACE PROCEDURE p_other IS
BEGIN
  NULL;
END p_other;
/
-- line 72
CREATE OR REPLACE PACKAGE pkg AS
  PROCEDURE add_emp(p_name VARCHAR2);
END pkg;
/
-- line 73
CREATE OR REPLACE PACKAGE BODY pkg AS
  PROCEDURE add_emp(p_name VARCHAR2) IS
  BEGIN
    INSERT INTO emp (id, dept_id, name) VALUES (emp_seq.NEXTVAL, 1, p_name);
  END add_emp;
END pkg;
/
-- line 74
CREATE OR REPLACE TRIGGER trg_emp BEFORE INSERT ON emp FOR EACH ROW
BEGIN
  :new.name := UPPER(:new.name);
END;
/
-- line 75
CREATE MATERIALIZED VIEW mv_dept AS SELECT id, name FROM dept
/
-- line 76
CREATE VIEW v_mv AS SELECT id FROM mv_dept
/
-- line 77
CREATE SYNONYM s_emp FOR emp
/
-- line 244
CREATE PUBLIC SYNONYM DBINE_DEPS_PUB FOR DBINE_DEPS.DEPT
/
-- line 312
CREATE USER DBINE_DEPS IDENTIFIED BY "Deps_123" QUOTA UNLIMITED ON users
/

-- source: crates/drivers/oracle/tests/functions.rs
-- line 53
ALTER USER dbine_fn IDENTIFIED BY "Fn_12345"
/
-- line 57
CREATE OR REPLACE FUNCTION dbine_fn.add_tax(amount NUMBER, rate NUMBER DEFAULT 0.21) RETURN NUMBER IS BEGIN RETURN amount * (1 + rate); END;
/
-- line 63
CREATE OR REPLACE PACKAGE dbine_fn.billing AS FUNCTION label(code VARCHAR2) RETURN VARCHAR2; PROCEDURE touch(id NUMBER); END;
/
-- line 71
CREATE OR REPLACE PROCEDURE dbine_fn.cleanup IS BEGIN NULL; END;
/

-- source: crates/drivers/oracle/tests/health.rs
-- line 52
ALTER USER dbine_health DEFAULT TABLESPACE users QUOTA UNLIMITED ON users
/
-- line 57
CREATE TABLE dbine_health.clientes (id NUMBER PRIMARY KEY, nombre VARCHAR2(50))
/
-- line 60
CREATE TABLE dbine_health.pedidos (id NUMBER, cliente_id NUMBER CONSTRAINT fk_ped_cli REFERENCES dbine_health.clientes(id))
/
-- line 63
INSERT INTO dbine_health.clientes VALUES (1, 'uno')
/
-- line 69
CREATE UNIQUE INDEX dbine_health.ix_nombre ON dbine_health.clientes(nombre)
/
-- line 72
ALTER INDEX dbine_health.ix_nombre UNUSABLE
/
-- line 75
CREATE FORCE VIEW dbine_health.v_rota AS SELECT * FROM dbine_health.no_existe
/
-- line 80
CREATE SEQUENCE dbine_health.sq_corta MAXVALUE 10 NOCYCLE NOCACHE
/
-- line 86
CREATE TABLE dbine_health.borrada (id NUMBER)
/

-- source: crates/drivers/oracle/tests/index_toggle.rs
-- line 104
CREATE USER DBINE_TOGGLE IDENTIFIED BY "Toggle_123" QUOTA UNLIMITED ON users
/
-- line 109
CREATE TABLE dbine_toggle.pedidos (id NUMBER CONSTRAINT pk_pedidos PRIMARY KEY, fecha DATE, total NUMBER);
CREATE INDEX dbine_toggle.ix_fecha ON dbine_toggle.pedidos (fecha);
INSERT INTO dbine_toggle.pedidos SELECT LEVEL, DATE '2026-01-01' + LEVEL, LEVEL FROM dual CONNECT BY LEVEL <= 200;
COMMIT;
/
-- line 129
INSERT INTO dbine_toggle.pedidos VALUES (1000, DATE '2027-01-01', 1)
/
-- line 140
INSERT INTO dbine_toggle.pedidos VALUES (1, NULL, NULL)
/
-- line 150
ALTER INDEX dbine_toggle.ix_fecha UNUSABLE
/
-- line 151
ALTER INDEX dbine_toggle.ix_fecha INVISIBLE
/
-- line 163
CREATE TABLE dbine_toggle.ventas (id NUMBER, d NUMBER)
  PARTITION BY RANGE (d) (PARTITION p1 VALUES LESS THAN (10), PARTITION p2 VALUES LESS THAN (MAXVALUE));
CREATE INDEX dbine_toggle.ix_ventas ON dbine_toggle.ventas (id) LOCAL;
INSERT INTO dbine_toggle.ventas VALUES (1, 5);
COMMIT;
ALTER INDEX dbine_toggle.ix_ventas MODIFY PARTITION p1 UNUSABLE;
/
-- line 183
CREATE TABLE dbine_toggle.iot (id NUMBER PRIMARY KEY, a NUMBER) ORGANIZATION INDEX
/

-- source: crates/drivers/oracle/tests/index_usage.rs
-- line 61
CREATE TABLE parent (id NUMBER CONSTRAINT pk_parent PRIMARY KEY);
CREATE TABLE t (
    id NUMBER CONSTRAINT pk_t PRIMARY KEY,
    a NUMBER, b NUMBER, c VARCHAR2(20),
    p NUMBER CONSTRAINT fk_t_parent REFERENCES parent (id)
);
CREATE INDEX ix_seeked ON t (a, c);
CREATE INDEX ix_untouched ON t (b DESC, UPPER(c));
INSERT INTO parent VALUES (1);
INSERT INTO t SELECT LEVEL, LEVEL, MOD(LEVEL, 7), 'x' || LEVEL, 1 FROM dual CONNECT BY LEVEL <= 500;
COMMIT;
/
-- line 102
ALTER SESSION SET "_iut_stat_collection_type" = ALL
/
-- line 210
INSERT INTO t SELECT FMT_from + LEVEL, FMT_from + LEVEL, MOD(LEVEL, 7), 'y' || LEVEL, 1 FROM dual CONNECT BY LEVEL <= 500;
COMMIT;
/
-- line 298
CREATE USER dbine_ixu_plain IDENTIFIED BY "Plain_123" QUOTA UNLIMITED ON users
/
-- line 347
ALTER INDEX FMT_ix MONITORING USAGE
/
-- line 385
CREATE USER dbine_ixu_reader IDENTIFIED BY "Reader_123"
/

-- source: crates/drivers/oracle/tests/integration.rs
-- line 67
DROP TABLE dbine_t PURGE
/
-- line 68
DROP VIEW dbine_v
/
-- line 69
DROP SEQUENCE dbine_seq
/
-- line 70
DROP PACKAGE dbine_pkg
/
-- line 71
DROP PROCEDURE dbine_proc
/
-- line 72
DROP FUNCTION dbine_fn
/
-- line 73
DROP MATERIALIZED VIEW dbine_mv
/
-- line 78
CREATE TABLE dbine_t (
  id NUMBER(10) PRIMARY KEY,
  name VARCHAR2(50) DEFAULT 'x' NOT NULL,
  amount NUMBER(12,2),
  big NUMBER,
  ts TIMESTAMP(6),
  d DATE,
  doc CLOB,
  bin RAW(4),
  ident NUMBER GENERATED BY DEFAULT AS IDENTITY
);
CREATE VIEW dbine_v AS SELECT id, name FROM dbine_t;
CREATE MATERIALIZED VIEW dbine_mv AS SELECT id FROM dbine_t;
CREATE SEQUENCE dbine_seq;
CREATE OR REPLACE PROCEDURE dbine_proc(p IN NUMBER) AS
BEGIN
  DBMS_OUTPUT.PUT_LINE('proc ' || p);
END;
/
CREATE OR REPLACE FUNCTION dbine_fn RETURN NUMBER AS BEGIN RETURN 1; END;
/
CREATE OR REPLACE PACKAGE dbine_pkg AS
  PROCEDURE hello;
END;
/
CREATE OR REPLACE PACKAGE BODY dbine_pkg AS
  PROCEDURE hello IS BEGIN DBMS_OUTPUT.PUT_LINE('hello; world'); END;
END;
/
CREATE OR REPLACE TRIGGER dbine_trg BEFORE INSERT ON dbine_t FOR EACH ROW
BEGIN
  :new.name := UPPER(:new.name);
END;
/
INSERT INTO dbine_t (id, name, amount, big, ts, d, doc, bin)
  VALUES (1, 'uno;dos', 1234.5, 123456789012345678901234567890, TIMESTAMP '2024-01-31 13:45:00.123',
          DATE '2024-02-01', 'texto largo', HEXTORAW('DEADBEEF'));
INSERT INTO dbine_t (id, name) VALUES (2, 'b');
exec dbine_proc(7);
BEGIN
  dbine_pkg.hello;
END;
/
/
-- line 139
SELECT COUNT(*) FROM dbine_t
/
-- line 204
SELECT *
FROM "DBINE"."DBINE_T"
FETCH FIRST 10 ROWS ONLY
/
-- line 222
SELECT 1 FROM dual; SELECT * FROM no_such_table; SELECT 2 FROM dual
/
-- line 241
DROP TABLE dbine_t PURGE
/
-- line 242
DROP VIEW dbine_v
/
-- line 243
DROP SEQUENCE dbine_seq
/
-- line 244
DROP PACKAGE dbine_pkg
/
-- line 245
DROP PROCEDURE dbine_proc
/
-- line 246
DROP FUNCTION dbine_fn
/
-- line 247
DROP MATERIALIZED VIEW dbine_mv
/
-- line 290
SELECT 1 FROM dual
/
-- line 300
CREATE OR REPLACE PROCEDURE dbine_broken AS BEGIN no_such_thing; END;
/
/
-- line 306
DROP PROCEDURE dbine_broken
/
-- line 322
DROP TABLE dbine_plan PURGE
/
-- line 329
CREATE TABLE dbine_plan (id NUMBER PRIMARY KEY, g NUMBER);
         INSERT INTO dbine_plan SELECT level, MOD(level, 10) FROM dual CONNECT BY level <= 1000;
         COMMIT
/
-- line 338
SELECT /*+ FULL(p) */ g, COUNT(*) FROM dbine_plan p WHERE id < :x GROUP BY g;
         DELETE FROM dbine_plan WHERE id < 100;
         CREATE TABLE dbine_nope (a NUMBER)
/
-- line 359
table access
/
-- line 365
SELECT COUNT(*) FROM dbine_plan
/
-- line 369
SELECT COUNT(*) FROM plan_table
/
-- line 375
SELECT COUNT(*) FROM dbine_plan WHERE g = 3; DELETE FROM dbine_plan WHERE id <= 100; SELECT COUNT(*) FROM dbine_plan
/
-- line 415
DROP TABLE dbine_plan PURGE
/
-- line 442
CREATE TABLE clientes (
  id NUMBER GENERATED BY DEFAULT AS IDENTITY CONSTRAINT pk_clientes PRIMARY KEY,
  email VARCHAR2(100 CHAR) NOT NULL,
  nombre VARCHAR2(50) DEFAULT 'anon' NOT NULL,
  activo NUMBER(1) DEFAULT 1,
  alta DATE DEFAULT SYSDATE,
  datos RAW(16),
  CONSTRAINT uq_clientes_email UNIQUE (email)
);
CREATE TABLE pedidos (
  id NUMBER(10) PRIMARY KEY,
  cliente_id NUMBER NOT NULL,
  total NUMBER(10,2),
  creado TIMESTAMP(6),
  notas CLOB,
  CONSTRAINT fk_pedidos_cliente FOREIGN KEY (cliente_id) REFERENCES clientes (id) ON DELETE CASCADE
);
CREATE TABLE lineas (
  pedido_id NUMBER(10),
  linea NUMBER(5),
  producto VARCHAR2(40),
  cliente_ref NUMBER,
  CONSTRAINT pk_lineas PRIMARY KEY (pedido_id, linea),
  CONSTRAINT fk_lineas_pedido FOREIGN KEY (pedido_id) REFERENCES pedidos (id),
  CONSTRAINT fk_lineas_cliente FOREIGN KEY (cliente_ref) REFERENCES clientes (id) ON DELETE SET NULL
);
CREATE UNIQUE INDEX ux_lineas_producto ON lineas (pedido_id, producto);
CREATE INDEX ix_pedidos_creado ON pedidos (creado DESC);
CREATE INDEX ix_clientes_nombre_up ON clientes (UPPER(nombre));
COMMENT ON TABLE clientes IS 'Clientes del ''sistema''';
COMMENT ON COLUMN clientes.email IS 'Correo';
/
-- line 604
SELECT SUM(activo), COUNT(*) FROM clientes
/
-- line 710
SELECT 1 FROM dual
/
-- line 744
DECLARE FMT_marker_slow NUMBER; BEGIN DBMS_SESSION.SLEEP(1.2); END;
/
-- line 745
SELECT 1 AS FMT_marker_fast FROM dual
/
-- line 804
DROP TABLE dbine_sync_hijo PURGE
/
-- line 805
DROP TABLE dbine_sync_padre PURGE
/
-- line 812
CREATE TABLE dbine_sync_padre (id NUMBER(10) CONSTRAINT pk_sync_padre PRIMARY KEY, codigo NUMBER(10) NOT NULL);
CREATE UNIQUE INDEX ux_sync_padre_codigo ON dbine_sync_padre (codigo);
CREATE TABLE dbine_sync_hijo (
  id NUMBER(10) CONSTRAINT pk_sync_hijo PRIMARY KEY,
  padre_id NUMBER(10),
  nombre VARCHAR2(20) NOT NULL,
  baja DATE,
  CONSTRAINT fk_sync_hijo_padre FOREIGN KEY (padre_id) REFERENCES dbine_sync_padre (id)
);
CREATE INDEX ix_sync_hijo_nombre ON dbine_sync_hijo (nombre);
INSERT INTO dbine_sync_padre VALUES (1, 10);
INSERT INTO dbine_sync_hijo VALUES (1, 1, 'uno', NULL);
/
-- line 925
DROP USER DBINE_VACIO CASCADE
/
-- line 930
CREATE USER DBINE_VACIO NO AUTHENTICATION
/
-- line 944
DROP USER DBINE_VACIO CASCADE
/

-- source: crates/drivers/oracle/tests/jobs.rs
-- line 201
ALTER SYSTEM SET job_queue_processes = FMT_queue SCOPE = MEMORY
/
-- line 481
CREATE USER DBINE_TEST_JOBS_USER IDENTIFIED BY "DbineJobs_2026"
/
-- line 506
CREATE ANY JOB reaches a user's job: {theirs:?}
/
-- line 522
ALTER on it
/
-- line 592
ALTER SYSTEM SET job_queue_processes = 0 SCOPE = MEMORY
/
-- line 600
ALTER SYSTEM SET job_queue_processes = FMT_queue SCOPE = MEMORY
/

-- source: crates/drivers/oracle/tests/lineage_graph.rs
-- line 56
CREATE TABLE dept (id NUMBER PRIMARY KEY, name VARCHAR2(30))
/
-- line 57
CREATE TABLE emp (id NUMBER PRIMARY KEY, dept_id NUMBER CONSTRAINT fk_emp_dept REFERENCES dept (id), name VARCHAR2(30))
/
-- line 58
CREATE TABLE lonely (id NUMBER)
/
-- line 59
CREATE SEQUENCE emp_seq
/
-- line 60
CREATE VIEW v_emp AS
SELECT e.id, e.name, d.name AS dname
  FROM emp e
  JOIN dept d ON d.id = e.dept_id
/
-- line 61
CREATE OR REPLACE FUNCTION f_count RETURN NUMBER IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM v_emp;
  RETURN n;
END f_count;
/
-- line 62
CREATE OR REPLACE PACKAGE pkg AS
  PROCEDURE add_emp(p_name VARCHAR2);
END pkg;
/
-- line 63
CREATE OR REPLACE PACKAGE BODY pkg AS
  PROCEDURE add_emp(p_name VARCHAR2) IS
    v NUMBER;
  BEGIN
    v := f_count;
    INSERT INTO emp (id, dept_id, name) VALUES (emp_seq.NEXTVAL, 1, p_name);
  END add_emp;
END pkg;
/
-- line 64
CREATE OR REPLACE TRIGGER trg_emp BEFORE INSERT ON emp FOR EACH ROW
BEGIN
  :new.name := UPPER(:new.name);
END;
/
-- line 65
CREATE SYNONYM s_emp FOR emp
/
-- line 66
CREATE OR REPLACE PROCEDURE p_job IS
BEGIN
  pkg.add_emp('x');
END p_job;
/
-- line 82
CREATE USER DBINE_LINEAGE_G IDENTIFIED BY "Lineage_123" QUOTA UNLIMITED ON users
/
-- line 98
CREATE DATABASE LINK lnk CONNECT TO DBINE_LINEAGE_G IDENTIFIED BY "Lineage_123" USING 'localhost:1521/FMT_service'
/
-- line 107
CREATE OR REPLACE PROCEDURE p_remote IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM emp@lnk;
END p_remote;
/
-- line 108
CREATE SYNONYM s_remote FOR dept@lnk
/

-- source: crates/drivers/oracle/tests/lineage_jobs.rs
-- line 83
CREATE PROCEDURE SYSTEM.DBINE_TEST_LJ_CARGA AS BEGIN NULL; END;
/

-- source: crates/drivers/oracle/tests/objects_page.rs
-- line 56
CREATE TABLE t_FMT_i (id NUMBER PRIMARY KEY)
/
-- line 59
CREATE TABLE FMT_t (id NUMBER)
/
-- line 61
CREATE VIEW v_FMT_i AS SELECT 1 AS x FROM dual
/
-- line 64
CREATE MATERIALIZED VIEW mv_a AS SELECT COUNT(*) AS n FROM t_00
/
-- line 65
CREATE PROCEDURE p_a AS BEGIN NULL; END;
/
-- line 66
CREATE FUNCTION f_a RETURN NUMBER AS BEGIN RETURN 1; END;
/
-- line 67
CREATE PACKAGE pk_a AS PROCEDURE x; END pk_a;
/
-- line 68
CREATE TRIGGER tr_a BEFORE INSERT ON t_00 FOR EACH ROW BEGIN NULL; END;
/
-- line 69
CREATE SEQUENCE s_a
/
-- line 70
CREATE SEQUENCE "S_b"
/
-- line 71
CREATE SYNONYM syn_a FOR t_01
/
-- line 72
CREATE TYPE ty_a AS OBJECT (x NUMBER);
/
-- line 79
CREATE PUBLIC SYNONYM "FMT_p" FOR DBINE_PAGES.t_02
/

-- source: crates/drivers/oracle/tests/permissions.rs
-- line 58
CREATE USER DBINE_PERM IDENTIFIED BY "Perm_123" QUOTA 10M ON USERS
/

-- source: crates/drivers/oracle/tests/reexecute.rs
-- line 84
CREATE TABLE dbine_rx_stats (id NUMBER, js JSON, cl CLOB, bl BLOB)
/
-- line 90
INSERT INTO dbine_rx_stats VALUES (FMT_i, JSON('{"n":FMT_i}'), 'texto FMT_i', HEXTORAW('0FMT_i'))
/
-- line 134
CREATE TABLE dbine_rx_bind (name VARCHAR2(200), cl CLOB)
/
-- line 139
INSERT INTO dbine_rx_bind SELECT 'n' || level, 'texto ' || level FROM dual CONNECT BY level <= 3
/
-- line 194
CREATE TABLE dbine_rx_wide (id NUMBER, a VARCHAR2(9), b VARCHAR2(9), c VARCHAR2(9), d VARCHAR2(9),
           e VARCHAR2(9), f VARCHAR2(9), g VARCHAR2(9), h VARCHAR2(9), i VARCHAR2(9), cl CLOB)
/
-- line 200
INSERT INTO dbine_rx_wide SELECT level, 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'igual'
           FROM dual CONNECT BY level <= 6
/

-- source: crates/drivers/oracle/tests/references.rs
-- line 60
CREATE TABLE dept (id NUMBER PRIMARY KEY, name VARCHAR2(30))
/
-- line 61
CREATE TABLE emp (id NUMBER PRIMARY KEY, dept_id NUMBER CONSTRAINT fk_emp_dept REFERENCES dept (id), name VARCHAR2(30))
/
-- line 62
CREATE SEQUENCE emp_seq
/
-- line 63
CREATE OR REPLACE TYPE t_addr AS OBJECT (street VARCHAR2(30))
/
-- line 64
CREATE TABLE cust (id NUMBER PRIMARY KEY, addr t_addr)
/
-- line 65
CREATE VIEW v_emp AS
SELECT e.id, e.name, d.name AS dname
  FROM emp e
  JOIN dept d ON d.id = e.dept_id
/
-- line 66
CREATE OR REPLACE FUNCTION f_count RETURN NUMBER IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM v_emp;
  DBMS_OUTPUT.PUT_LINE(n);
  RETURN n;
END f_count;
/
-- line 67
CREATE OR REPLACE PACKAGE pkg AS
  PROCEDURE add_emp(p_name VARCHAR2);
END pkg;
/
-- line 68
CREATE OR REPLACE PACKAGE BODY pkg AS
  PROCEDURE add_emp(p_name VARCHAR2) IS
    v NUMBER;
  BEGIN
    v := f_count;
    INSERT INTO emp (id, dept_id, name) VALUES (emp_seq.NEXTVAL, 1, p_name);
  END add_emp;
END pkg;
/
-- line 69
CREATE OR REPLACE TRIGGER trg_emp BEFORE INSERT ON emp FOR EACH ROW
BEGIN
  :new.name := UPPER(:new.name);
END;
/
-- line 70
CREATE MATERIALIZED VIEW mv_dept AS SELECT id, name FROM dept
/
-- line 71
CREATE VIEW v_mv AS SELECT id FROM mv_dept
/
-- line 72
CREATE SYNONYM s_emp FOR emp
/
-- line 73
CREATE VIEW v_sys AS SELECT username FROM all_users
/
-- line 75
CREATE OR REPLACE PROCEDURE p_bad IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM dept;
  SELECT COUNT(*) INTO n FROM no_such_table;
END p_bad;
/
-- line 288
CREATE USER DBINE_LINEAGE IDENTIFIED BY "Lineage_123" QUOTA UNLIMITED ON users
/
-- line 294
CREATE OR REPLACE DIRECTORY DBINE_LINEAGE_DIR AS '/tmp/dbine_lineage'
/
-- line 319
CREATE PUBLIC SYNONYM DBINE_LINEAGE_PUB FOR DBINE_LINEAGE.DEPT
/
-- line 324
CREATE VIEW v_pub AS SELECT id FROM DBINE_LINEAGE_PUB
/
-- line 327
CREATE TABLE ext_t (id NUMBER, name VARCHAR2(30)) ORGANIZATION EXTERNAL (TYPE ORACLE_LOADER DEFAULT DIRECTORY DBINE_LINEAGE_DIR ACCESS PARAMETERS (FIELDS TERMINATED BY ',') LOCATION ('data.csv', DBINE_LINEAGE_DIR:'more.csv'))
/
-- line 331
CREATE DATABASE LINK lnk CONNECT TO DBINE_LINEAGE IDENTIFIED BY "Lineage_123" USING 'localhost:1521/FMT_service'
/
-- line 341
CREATE VIEW v_remote AS
SELECT d.id
  FROM dept d
  JOIN emp@lnk e ON e.dept_id = d.id
/
-- line 342
CREATE OR REPLACE PROCEDURE p_remote IS
  n NUMBER;
BEGIN
  SELECT COUNT(*) INTO n FROM emp@lnk;
END p_remote;
/
-- line 343
CREATE SYNONYM s_remote FOR dept@lnk
/
-- line 344
CREATE MATERIALIZED VIEW mv_remote AS SELECT id, name FROM dept@lnk
/

-- source: crates/drivers/oracle/tests/rename.rs
-- line 210
CREATE TABLE t (id NUMBER PRIMARY KEY, pepe NUMBER CONSTRAINT ck_t_pepe CHECK (pepe >= 0))
/
-- line 211
CREATE TABLE t2 (id NUMBER PRIMARY KEY, t_id NUMBER CONSTRAINT fk_t2_t REFERENCES t (id))
/
-- line 212
CREATE INDEX ix_t_pepe ON t (pepe)
/
-- line 213
CREATE TABLE otra (id NUMBER PRIMARY KEY, pepe NUMBER)
/
-- line 214
INSERT INTO t VALUES (1, 10)
/
-- line 215
INSERT INTO otra VALUES (1, 5)
/
-- line 216
CREATE VIEW v AS SELECT id, pepe FROM t
/
-- line 217
CREATE OR REPLACE PROCEDURE p_usa AS
BEGIN
  UPDATE t SET pepe = pepe + 1;
END p_usa;
/
-- line 218
CREATE OR REPLACE PROCEDURE p_din AS
BEGIN
  EXECUTE IMMEDIATE 'UPDATE t SET pepe = 0';
END p_din;
/
-- line 219
CREATE OR REPLACE PROCEDURE p_otra AS
BEGIN
  UPDATE otra SET pepe = pepe + 1;
END p_otra;
/
-- line 220
CREATE OR REPLACE PROCEDURE p_llama AS
BEGIN
  p_usa;
END p_llama;
/
-- line 221
CREATE OR REPLACE PACKAGE pk AS
  FUNCTION total RETURN NUMBER;
END pk;
/
-- line 222
CREATE OR REPLACE PACKAGE BODY pk AS
  FUNCTION total RETURN NUMBER IS n NUMBER;
  BEGIN
    SELECT SUM(pepe) INTO n FROM t;
    RETURN n;
  END total;
END pk;
/
-- line 223
CREATE OR REPLACE TRIGGER trg_t BEFORE INSERT ON t FOR EACH ROW
BEGIN
  IF :new.pepe IS NULL THEN :new.pepe := 0; END IF;
END;
/
-- line 224
CREATE SEQUENCE sq
/
-- line 225
CREATE SYNONYM sy FOR t
/
-- line 247
CREATE USER DBINE_RENAME IDENTIFIED BY "Rename_123" QUOTA UNLIMITED ON users
/
-- line 294
INSERT INTO clientes (id) VALUES (2)
/
-- line 343
INSERT INTO clientes VALUES (3, -1)
/
-- line 410
CREATE VIEW v_sobre_v AS SELECT id FROM v
/
-- line 510
CREATE OR REPLACE FUNCTION usa_pk RETURN NUMBER AS BEGIN RETURN pk.total; END usa_pk;
/

-- source: crates/drivers/oracle/tests/scheduler.rs
-- line 394
ALTER SYSTEM SET job_queue_processes = 4 SCOPE = MEMORY
/
-- line 406
ALTER SYSTEM SET job_queue_processes = 4 SCOPE = MEMORY
/
-- line 445
ALTER SYSTEM SET job_queue_processes = FMT_queue SCOPE = MEMORY
/
-- line 453
ALTER SYSTEM SET job_queue_processes = FMT_q SCOPE = MEMORY
/
-- line 507
CREATE OR REPLACE PROCEDURE dbine_test_sched_proc(p_n NUMBER, p_job VARCHAR2) AS BEGIN NULL; END;
/
-- line 512
CREATE OR REPLACE TYPE dbine_test_sched_t AS OBJECT (x NUMBER)
/
-- line 1546
CREATE USER DBINE_TEST_SCHED_USER IDENTIFIED BY "DbineSched_2026" QUOTA UNLIMITED ON users
/

-- source: crates/drivers/oracle/tests/script.rs
-- line 220
CREATE TABLE dbine_scr_t (a NUMBER)
/
-- line 223
create or replace
procedure dbine_scr_p as
begin
  no_such_thing;
end;
/
-- line 262
create or replace package dbine_scr_pk as
  procedure p;
end;
/
-- line 265
create or replace package body dbine_scr_pk as
  procedure p is
  begin
    nope;
  end;
end;
/
-- line 279
create or replace trigger dbine_scr_trg
before insert on dbine_scr_t
for each row
declare
  x number;
begin
  :new.a := nope;
end;
/
-- line 303
create or replace procedure dbine_scr_p as
begin
  null;
end;
/
-- line 329
CREATE TABLE dbine_scr_tx (a NUMBER)
/
-- line 335
insert into dbine_scr_tx values (1)
/
-- line 363
insert into dbine_scr_tx values (3)
/
-- line 364
insert into dbine_scr_tx values ('x')
/
-- line 421
ALTER SESSION SET CURRENT_SCHEMA = SYS
/
-- line 451
ALTER SESSION SET CURRENT_SCHEMA = SYSTEM
/
-- line 599
CREATE TABLE dbine_whole_t (id NUMBER PRIMARY KEY)
/
-- line 604
INSERT INTO dbine_whole_t VALUES (1);
INSERT INTO dbine_whole_t VALUES (1);
SELECT 1 FROM dual;
/

-- source: crates/drivers/oracle/tests/search.rs
-- line 114
CREATE TABLE ventas (id NUMBER PRIMARY KEY, total NUMBER)
/
-- line 115
CREATE INDEX ix_ventas_total ON ventas (total)
/
-- line 116
CREATE TABLE ventas_hist (id NUMBER)
/
-- line 117
CREATE VIEW v_ventas AS
SELECT id, total
FROM ventas
WHERE total > 0
/
-- line 118
CREATE VIEW v_anio AS SELECT 'AÑO 100%_x' AS etiqueta FROM dual
/
-- line 119
CREATE MATERIALIZED VIEW mv_ventas AS SELECT SUM(total) AS t FROM ventas
/
-- line 120
CREATE PROCEDURE p_total AS
  n NUMBER;
BEGIN
  SELECT SUM(total) INTO n FROM ventas;
  SELECT COUNT(*) INTO n FROM ventas_hist;
END;
/
-- line 121
CREATE FUNCTION f_uno RETURN VARCHAR2 AS
BEGIN
  RETURN '100%_x';
END;
/
-- line 122
CREATE PACKAGE pk_ventas AS
  PROCEDURE cerrar;
END pk_ventas;
/
-- line 123
CREATE PACKAGE BODY pk_ventas AS
  PROCEDURE cerrar IS
  BEGIN
    UPDATE ventas SET total = 0;
  END;
END pk_ventas;
/
-- line 124
CREATE TRIGGER t_ventas BEFORE INSERT ON ventas FOR EACH ROW
BEGIN
  :NEW.total := NVL(:NEW.total, 0);
END;
/
-- line 125
CREATE TYPE t_monto AS OBJECT (valor NUMBER, MEMBER FUNCTION doble RETURN NUMBER);
/
-- line 126
CREATE TYPE BODY t_monto AS
  MEMBER FUNCTION doble RETURN NUMBER IS
  BEGIN
    RETURN valor * 2; -- ventas
  END;
END;
/
-- line 127
CREATE SEQUENCE seq_ventas START WITH 10
/
-- line 128
CREATE SYNONYM s_ventas FOR ventas
/
-- line 129
CREATE PUBLIC SYNONYM s_ventas_pub FOR dbine_search.ventas
/

-- source: crates/drivers/oracle/tests/security.rs
-- line 60
CREATE USER DBINE_SEC NO AUTHENTICATION QUOTA UNLIMITED ON USERS
/
-- line 65
CREATE TABLE DBINE_SEC.FACTURAS (ID NUMBER PRIMARY KEY, TOTAL NUMBER(10,2))
/
-- line 340
CREATE USER DBINE_PRIVT NO AUTHENTICATION QUOTA UNLIMITED ON USERS
/
-- line 348
CREATE USER DBINE_PRIVU NO AUTHENTICATION
/
-- line 350
CREATE TABLE DBINE_PRIVT.T (ID NUMBER PRIMARY KEY)
/
-- line 351
CREATE VIEW DBINE_PRIVT.V AS SELECT ID FROM DBINE_PRIVT.T
/
-- line 352
CREATE MATERIALIZED VIEW DBINE_PRIVT.MV AS SELECT ID FROM DBINE_PRIVT.T
/
-- line 353
CREATE PROCEDURE DBINE_PRIVT.P AS BEGIN NULL; END;
/
-- line 354
CREATE FUNCTION DBINE_PRIVT.F RETURN NUMBER AS BEGIN RETURN 1; END;
/
-- line 355
CREATE PACKAGE DBINE_PRIVT.PK AS X NUMBER; END;
/
-- line 356
CREATE SEQUENCE DBINE_PRIVT.S
/

-- source: crates/drivers/oracle/tests/sort.rs
-- line 72
CREATE TABLE DBINE_SORT ("id" NUMBER(10) PRIMARY KEY, "Grupo Mixto" VARCHAR2(10), "Valor" NUMBER(10))
/
-- line 73
INSERT INTO DBINE_SORT VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15)
/

-- source: crates/drivers/oracle/tests/spatial.rs
-- line 79
CREATE TABLE DBINE_GEO_MAP (ID NUMBER PRIMARY KEY, NAME VARCHAR2(20), "Geom" SDO_GEOMETRY)
/
-- line 82
CREATE TABLE DBINE_GEO_LBL (ID NUMBER PRIMARY KEY, LABEL VARCHAR2(20))
/
-- line 87
INSERT INTO DBINE_GEO_MAP VALUES (1, 'point', SDO_GEOMETRY(2001, 4326, SDO_POINT_TYPE(-58.3816, -34.6037, NULL), NULL, NULL))
/
-- line 93
INSERT INTO DBINE_GEO_MAP VALUES (2, 'polygon', SDO_GEOMETRY(2003, 8307, NULL, SDO_ELEM_INFO_ARRAY(1, 1003, 1), SDO_ORDINATE_ARRAY(-59, -35, -58, -35, -58, -34, -59, -34, -59, -35)))
/
-- line 97
INSERT INTO DBINE_GEO_MAP VALUES (3, 'null', NULL)
/
-- line 98
INSERT INTO DBINE_GEO_MAP VALUES (4, 'no srid', SDO_GEOMETRY(2001, NULL, SDO_POINT_TYPE(10, 20, NULL), NULL, NULL))
/
-- line 108
INSERT INTO DBINE_GEO_LBL VALUES (1, 'uno'), (2, 'dos'), (3, 'tres'), (4, 'cuatro'), (5, 'cinco')
/

-- source: crates/drivers/oracle/tests/statement_eta.rs
-- line 223
CREATE USER FMT_user IDENTIFIED BY "Dbine_eta_1"
/

-- source: crates/drivers/oracle/tests/stats.rs
-- line 53
ALTER USER dbine_stats DEFAULT TABLESPACE users QUOTA UNLIMITED ON users
/
-- line 64
CREATE TABLE dbine_stats.clientes (id NUMBER PRIMARY KEY, nombre VARCHAR2(50))
/
-- line 67
INSERT INTO dbine_stats.clientes SELECT level, 'c' || level FROM dual CONNECT BY level <= 250
/
-- line 71
CREATE VIEW dbine_stats.v_clientes AS SELECT id, nombre FROM dbine_stats.clientes
/
-- line 79
CREATE MATERIALIZED VIEW dbine_stats.mv_clientes AS SELECT id FROM dbine_stats.clientes WHERE id <= 10
/
-- line 91
CREATE TABLE dbine_stats.nueva (id NUMBER)
/

-- source: crates/drivers/oracle/tests/transfer.rs
-- line 191
CREATE TABLE FMT_t (
  id NUMBER(10) PRIMARY KEY,
  n NUMBER(38,10),
  big NUMBER,
  huge NUMBER(38),
  bf BINARY_FLOAT,
  bd BINARY_DOUBLE,
  vc VARCHAR2(100),
  nv NVARCHAR2(50),
  ch CHAR(5),
  cl CLOB,
  ncl NCLOB,
  rw RAW(16),
  bl BLOB,
  d DATE,
  ts TIMESTAMP(9),
  tstz TIMESTAMP(6) WITH TIME ZONE,
  tsltz TIMESTAMP(6) WITH LOCAL TIME ZONE,
  ids INTERVAL DAY(3) TO SECOND(6),
  iym INTERVAL YEAR(3) TO MONTH,
  js JSON,
  flag BOOLEAN
)
/
-- line 195
INSERT INTO dbine_tr_src VALUES (1, 12345678901234567890.0123456789, 3.14159265358979323846264338327950288,
           99999999999999999999999999999999999999, 1.5, 2.718281828459045, 'hola ñandú 😀', N'ünï', 'ab',
           'texto', N'ñ', HEXTORAW('00FF10'), HEXTORAW('DEADBEEF'),
           TO_DATE('2024-02-29 23:59:58', 'YYYY-MM-DD HH24:MI:SS'),
           TO_TIMESTAMP('2024-01-31 13:45:07.123456789', 'YYYY-MM-DD HH24:MI:SS.FF9'),
           TO_TIMESTAMP_TZ('2024-01-31 13:45:07.5 -03:00', 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM'),
           TO_TIMESTAMP_TZ('2024-06-01 10:00:00 +02:00', 'YYYY-MM-DD HH24:MI:SS TZH:TZM'),
           INTERVAL '-5 04:03:02.5' DAY TO SECOND, INTERVAL '2-7' YEAR TO MONTH,
           JSON('{"a":[1,2.5,"x"],"b":{"c":null,"d":true}}'), TRUE)
/
-- line 206
INSERT INTO dbine_tr_src (id) VALUES (2)
/
-- line 207
INSERT INTO dbine_tr_src (id, n, big, bf, bd, flag) VALUES (3, -0.5, -12, -1e30, 1e-300, FALSE)
/
-- line 230
INSERT INTO dbine_tr_src (id, n, vc, js, tstz, cl, rw)
         SELECT 9 + level, level / 3, 'v' || level, JSON('{"k":' || level || ',"s":"x"}'), SYSTIMESTAMP,
                RPAD('c', MOD(level, 5000) + 1, 'c'), HEXTORAW(LPAD(TO_CHAR(level, 'FMXXXX'), 8, '0'))
         FROM dual CONNECT BY level <= 3000
/
-- line 347
CREATE TABLE dbine_tr_always (id NUMBER GENERATED ALWAYS AS IDENTITY, v VARCHAR2(10))
/
-- line 350
CREATE TABLE dbine_tr_default (id NUMBER GENERATED BY DEFAULT AS IDENTITY, v VARCHAR2(10))
/
-- line 424
CREATE TABLE FMT_t (id NUMBER(10) PRIMARY KEY, amount NUMBER(12,2), name VARCHAR2(50), d DATE, ts TIMESTAMP(6), x BINARY_DOUBLE, note VARCHAR2(200))
/
-- line 429
INSERT /*+ APPEND */ INTO dbine_tr_bench
             SELECT level, ROUND(DBMS_RANDOM.VALUE(-1e6, 1e6), 2), 'nombre ' || level, DATE '2020-01-01' + MOD(level, 2000),
                    SYSTIMESTAMP - NUMTODSINTERVAL(level, 'SECOND'), level / 7,
                    CASE WHEN MOD(level, 10) = 0 THEN NULL ELSE RPAD('n', MOD(level, 150), 'z') END
             FROM dual CONNECT BY level <= FMT_ROWS
/
-- line 538
CREATE TABLE DBINE_TR_EDGE (id NUMBER PRIMARY KEY, v VARCHAR2(20))
/
-- line 577
CREATE TABLE DBINE_TR_EDGE (id NUMBER PRIMARY KEY, cl CLOB, ncl NCLOB, bl BLOB, rw RAW(16), oid RAW(12), vc VARCHAR2(10), n NUMBER)
/
-- line 758
CREATE TABLE DBINE_TR_EDGE (id NUMBER(10) PRIMARY KEY, amount NUMBER(12,2), name VARCHAR2(50), d DATE, ts TIMESTAMP(6), x BINARY_DOUBLE, note VARCHAR2(200))
/
-- line 762
INSERT INTO dbine_tr_zsrc VALUES (1, TO_DATE('-0044-03-15 12:00:00', 'SYYYY-MM-DD HH24:MI:SS'),
           TIMESTAMP '-0044-03-15 12:00:00.5', TIMESTAMP '-0044-03-15 12:00:00 +01:00',
           JSON('{"big":12345678901234567890123.456789,"t":{"$oracleTimestamp":"2024-01-31T13:45:07"},"r":{"$binary":"3q2+7w=="}}' EXTENDED))
/
-- line 769
INSERT INTO dbine_tr_zsrc (id, tz) VALUES (2, TIMESTAMP '2024-07-01 10:00:00.123456789 America/Argentina/Buenos_Aires')
/
-- line 772
INSERT INTO dbine_tr_zsrc (id, tz) VALUES (3, TIMESTAMP '2024-11-03 01:30:00 America/New_York EST')
/
-- line 886
CREATE TABLE DBINE_TR_EDGE (id NUMBER(10) PRIMARY KEY, amount NUMBER(12,2), name VARCHAR2(50), d DATE, ts TIMESTAMP(6), x BINARY_DOUBLE, note VARCHAR2(200))
/
-- line 890
INSERT INTO dbine_tr_ssrc SELECT level, TIMESTAMP '2024-07-01 10:00:00 America/New_York', JSON('{"n":' || level || '}'), 'texto ' || level
           FROM dual CONNECT BY level <= 3
/

-- source: crates/drivers/oracle/tests/vector_search.rs
-- line 207
CREATE TABLE DBINE_E2E_VSEARCH (ID NUMBER PRIMARY KEY, CAT VARCHAR2(10), V VECTOR(3, FLOAT32), B VECTOR(8, BINARY), SP VECTOR(5, FLOAT32, SPARSE))
/
-- line 222
INSERT INTO DBINE_E2E_VSEARCH (ID, CAT, V, B, SP) VALUES (FMT_id, 'FMT_cat', 'FMT_v', 'FMT_b', 'FMT_sp')
/
-- line 255
CREATE TABLE DBINE_E2E_VSEARCH_IX (ID NUMBER PRIMARY KEY, V VECTOR(3, FLOAT32))
/
-- line 261
INSERT INTO DBINE_E2E_VSEARCH_IX (ID, V) SELECT LEVEL, CASE LEVEL WHEN 1 THEN '[1,0,0]' WHEN 2 THEN '[0,1,0]' WHEN 3 THEN '[0.9,0.1,0]' ELSE '[-1,' || LEVEL || ',0]' END FROM dual CONNECT BY LEVEL <= 2000
/
-- line 270
CREATE VECTOR INDEX DBINE_E2E_VSEARCH_IX_IVF ON DBINE_E2E_VSEARCH_IX (V) ORGANIZATION NEIGHBOR PARTITIONS DISTANCE COSINE
/

-- source: crates/drivers/oracle/tests/vectors.rs
-- line 944
CREATE USER DBINE_VEC_PLAIN IDENTIFIED BY "Plain_123" QUOTA 20M ON USERS
/


-- source: valid SQL the parser doesn't read (review of the syntax check)
SELECT * FROM t WHERE ROWNUM <= 5
/
SELECT a FROM t START WITH parent IS NULL CONNECT BY PRIOR id = parent
/
SELECT * FROM t FETCH FIRST 5 ROWS ONLY
/
SELECT a.id FROM a, b WHERE a.id = b.id(+)
/
SELECT LISTAGG(a, ',') WITHIN GROUP (ORDER BY a) FROM t
/
SELECT * FROM t SAMPLE (10)
/
SELECT * FROM t AS OF TIMESTAMP SYSTIMESTAMP
/
SELECT * FROM t PARTITION (p1)
/
SELECT DECODE(a, 1, 'x', 'y') FROM t
/
SELECT a FROM t FOR UPDATE OF a NOWAIT
/
SELECT q'[it's]' FROM dual
/
SELECT * FROM TABLE(f())
/
