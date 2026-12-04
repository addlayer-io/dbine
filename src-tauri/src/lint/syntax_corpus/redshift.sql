-- source: crates/drivers/postgres/tests/integration.rs
-- line 72
DROP SCHEMA IF EXISTS dbine_t CASCADE;
-- line 77
CREATE SCHEMA dbine_t;
         CREATE TABLE dbine_t.items (id serial PRIMARY KEY, name varchar(40) NOT NULL DEFAULT 'x', price numeric(10,2));
         INSERT INTO dbine_t.items (name, price) VALUES ('a', 1.5), ('b', 2), ('c', NULL);
         CREATE VIEW dbine_t.v_items AS SELECT id, name FROM dbine_t.items;
-- line 87
CREATE MATERIALIZED VIEW dbine_t.mv_items AS SELECT count(*) AS n FROM dbine_t.items;
-- line 88
CREATE FUNCTION dbine_t.add_one(x int) RETURNS int LANGUAGE sql AS 'SELECT x + 1';
-- line 89
CREATE PROCEDURE dbine_t.noop() LANGUAGE sql AS 'SELECT 1';
-- line 93
CREATE FUNCTION dbine_t.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
             CREATE TRIGGER items_trg BEFORE INSERT ON dbine_t.items FOR EACH ROW EXECUTE FUNCTION dbine_t.trg();
-- line 107
CREATE EXTENSION IF NOT EXISTS timescaledb;
             CREATE TABLE dbine_t.metrics (ts timestamptz NOT NULL, v double precision);
             SELECT create_hypertable('dbine_t.metrics', 'ts');
             INSERT INTO dbine_t.metrics VALUES (now(), 1), (now() - interval '30 days', 2);
-- line 188
SELECT * FROM generate_series(1, 10);
-- line 198
UPDATE dbine_t.items SET price = 3 WHERE name <> 'a';
-- line 205
DO $$ BEGIN RAISE NOTICE 'hola'; END $$;
-- line 229
SELECT 1;
-- line 248
DROP SCHEMA dbine_t CASCADE;

-- source: crates/drivers/postgres/tests/objects_page.rs
-- line 77
CREATE SCHEMA FMT_s;
-- line 78
CREATE VIEW FMT_s.vFMT_i AS SELECT 1 AS a;
-- line 80
CREATE TABLE FMT_s."Orders" (a int);
-- line 81
CREATE VIEW FMT_s.orders AS SELECT 1 AS a;
-- line 82
CREATE TABLE FMT_s."pct%_x" (a int);
-- line 83
CREATE TABLE FMT_s.pctax (a int);
-- line 84
CREATE TABLE FMT_s.t_same (a int);
-- line 85
CREATE FUNCTION FMT_s.t_same() RETURNS int LANGUAGE sql AS 'SELECT 1';
-- line 86
CREATE FUNCTION FMT_s.t_same(x int) RETURNS int LANGUAGE sql AS 'SELECT 2';
-- line 87
CREATE SEQUENCE FMT_s.s_one;
-- line 88
CREATE TYPE FMT_s.mood AS ENUM ('a', 'b');
-- line 89
CREATE MATERIALIZED VIEW FMT_s.mv_one AS SELECT 1 AS a;
-- line 91
CREATE FUNCTION FMT_s.trg_fn() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RETURN NEW; END$$;
-- line 94
CREATE TRIGGER trg_same BEFORE INSERT ON FMT_s.t_same FOR EACH ROW EXECUTE PROCEDURE FMT_s.trg_fn();
-- line 97
CREATE TRIGGER trg_same BEFORE INSERT ON FMT_s."Orders" FOR EACH ROW EXECUTE PROCEDURE FMT_s.trg_fn();
-- line 99
CREATE SYNONYM FMT_s.syn_one FOR FMT_s.t_same;
-- line 102
CREATE DOMAIN FMT_s.d_one AS INT;

