-- source: crates/drivers/postgres/tests/backup.rs
-- line 95
CREATE DATABASE dbine_bk;
-- line 99
CREATE TABLE facturas (id INT PRIMARY KEY, total DECIMAL);
-- line 102
INSERT INTO facturas VALUES (1, 10.5), (2, 20);
-- line 112
INSERT INTO facturas VALUES (3, 30);
-- line 204
CREATE TABLE doc.dbine_bk_t (id INT PRIMARY KEY, nombre TEXT);
-- line 209
INSERT INTO doc.dbine_bk_t VALUES (1, 'uno'), (2, 'dos');
-- line 306
CREATE TABLE dbine_bk_t (id INT PRIMARY KEY, nombre VARCHAR(20));
-- line 311
INSERT INTO dbine_bk_t VALUES (1, 'uno'), (2, 'd''os');
-- line 337
INSERT INTO dbine_bk_t VALUES (3, 'tres');

-- source: crates/drivers/postgres/tests/blocking.rs
-- line 71
CREATE TABLE dbine_lock (id int PRIMARY KEY, v int);
-- line 75
INSERT INTO dbine_lock VALUES (1, 0);

-- source: crates/drivers/postgres/tests/clone.rs
-- line 69
CREATE EXTENSION IF NOT EXISTS btree_gist;
CREATE EXTENSION IF NOT EXISTS citext;
CREATE SCHEMA app;
COMMENT ON SCHEMA app IS 'La aplicación';
CREATE COLLATION app.ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE TYPE app.mood AS ENUM ('sad', 'ok', 'happy');
COMMENT ON TYPE app.mood IS 'Ánimo';
CREATE TYPE app.addr AS (street text, zip int);
CREATE DOMAIN app.posint AS int NOT NULL DEFAULT 1 CONSTRAINT posint_pos CHECK (VALUE > 0);
COMMENT ON DOMAIN app.posint IS 'Positivo';
CREATE TYPE app.floatrange AS RANGE (subtype = float8, subtype_diff = float8mi);
CREATE SEQUENCE app.counter START 100 INCREMENT 5;
COMMENT ON SEQUENCE app.counter IS 'Códigos';
CREATE FUNCTION app.next_code() RETURNS text LANGUAGE sql AS $$ SELECT 'C' || nextval('app.counter') $$;
CREATE TABLE app.customer (
    id int GENERATED ALWAYS AS IDENTITY (START WITH 10 INCREMENT BY 2 CACHE 3) PRIMARY KEY WITH (fillfactor = 90),
    code text NOT NULL DEFAULT app.next_code(),
    name text COLLATE app.ci NOT NULL,
    email citext UNIQUE,
    mood app.mood DEFAULT 'ok',
    addr app.addr,
    qty app.posint,
    total numeric(12,2) GENERATED ALWAYS AS (qty * 1.5) STORED,
    tags text[],
    during tstzrange,
    fr app.floatrange,
    body text,
    CONSTRAINT qty_chk CHECK (qty < 1000) NOT VALID,
    CONSTRAINT no_overlap EXCLUDE USING gist (id WITH =, during WITH &&) WHERE (id > 0)
) WITH (fillfactor = 80, autovacuum_enabled = false);
ALTER TABLE app.customer ALTER COLUMN body SET STORAGE EXTERNAL;
ALTER TABLE app.customer ALTER COLUMN body SET COMPRESSION pglz;
ALTER TABLE app.customer ALTER COLUMN name SET STATISTICS 500;
ALTER TABLE app.customer SET (toast.autovacuum_enabled = false);
ALTER TABLE app.customer REPLICA IDENTITY FULL;
CREATE INDEX cust_lower_name ON app.customer USING btree (lower(name)) INCLUDE (email) WITH (fillfactor = 70);
CREATE INDEX cust_tags ON app.customer USING gin (tags);
CREATE INDEX cust_code ON app.customer USING hash (code);
CREATE INDEX cust_mood ON app.customer (mood) WHERE mood <> 'ok';
ALTER TABLE app.customer CLUSTER ON cust_lower_name;
COMMENT ON TABLE app.customer IS 'Clientes';
COMMENT ON COLUMN app.customer.name IS 'Nombre';
COMMENT ON CONSTRAINT qty_chk ON app.customer IS 'Tope';
COMMENT ON INDEX app.cust_tags IS 'Etiquetas';
CREATE TABLE app.orders (
    id bigserial,
    customer_id int NOT NULL REFERENCES app.customer (id) ON DELETE CASCADE DEFERRABLE,
    placed date NOT NULL,
    amount numeric(10,2),
    PRIMARY KEY (id, placed, customer_id)
) PARTITION BY RANGE (placed);
CREATE TABLE app.orders_2024 PARTITION OF app.orders FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
CREATE TABLE app.orders_2025 PARTITION OF app.orders FOR VALUES FROM ('2025-01-01') TO ('2026-01-01') PARTITION BY LIST (customer_id);
CREATE TABLE app.orders_2025_a PARTITION OF app.orders_2025 FOR VALUES IN (10, 12);
CREATE TABLE app.orders_2025_rest PARTITION OF app.orders_2025 DEFAULT;
CREATE TABLE app.orders_default PARTITION OF app.orders DEFAULT;
CREATE INDEX orders_amount ON app.orders (amount) WHERE amount > 0;
CREATE INDEX orders_2024_only ON app.orders_2024 (customer_id);
CREATE UNLOGGED TABLE app.scratch (k text PRIMARY KEY, v jsonb DEFAULT '{}');
CREATE TABLE app.base_log (at timestamptz NOT NULL DEFAULT now(), who text);
CREATE TABLE app.audit (msg text) INHERITS (app.base_log);
CREATE FUNCTION app.touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN NEW.body := coalesce(NEW.body, ''); RETURN NEW; END $$;
COMMENT ON FUNCTION app.touch() IS 'Toca';
CREATE TRIGGER customer_touch BEFORE INSERT OR UPDATE ON app.customer FOR EACH ROW EXECUTE FUNCTION app.touch();
CREATE TRIGGER customer_off AFTER DELETE ON app.customer FOR EACH ROW EXECUTE FUNCTION app.touch();
ALTER TABLE app.customer DISABLE TRIGGER customer_off;
COMMENT ON TRIGGER customer_touch ON app.customer IS 'Antes';
CREATE PROCEDURE app.reset_counter() LANGUAGE sql AS $$ SELECT setval('app.counter', 100) $$;
CREATE FUNCTION app.customer_count() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM app.customer; END;
CREATE FUNCTION app.first_customer() RETURNS app.customer LANGUAGE sql AS $$ SELECT * FROM app.customer ORDER BY id LIMIT 1 $$;
CREATE VIEW app.active AS SELECT id, name, qty FROM app.customer WHERE qty > 0 WITH LOCAL CHECK OPTION;
CREATE VIEW app.active_names AS SELECT name FROM app.active;
COMMENT ON VIEW app.active IS 'Activos';
COMMENT ON COLUMN app.active.name IS 'Nombre activo';
CREATE MATERIALIZED VIEW app.totals AS SELECT customer_id, sum(amount) AS s FROM app.orders GROUP BY 1;
CREATE UNIQUE INDEX totals_pk ON app.totals (customer_id);
COMMENT ON MATERIALIZED VIEW app.totals IS 'Totales';
ALTER TABLE app.customer ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.customer FORCE ROW LEVEL SECURITY;
CREATE POLICY see ON app.customer FOR SELECT TO PUBLIC USING (qty > 0);
CREATE POLICY add ON app.customer AS RESTRICTIVE FOR INSERT TO postgres WITH CHECK (qty IS NOT NULL);
COMMENT ON POLICY see ON app.customer IS 'Ver';
INSERT INTO app.customer (name, email, mood, addr, qty, tags, during, fr, body)
SELECT 'n' || i, 'e' || i || '@x', 'happy', ROW('calle ' || i, i)::app.addr, i, ARRAY['a', 'b'],
       tstzrange(now() + make_interval(days => i), now() + make_interval(days => i + 1)), '[1.5,2.5)', repeat('x', 10)
FROM generate_series(1, 20) i;
INSERT INTO app.orders (customer_id, placed, amount) SELECT 10 + 2 * (i % 20), DATE '2024-06-01' + i * 7, i FROM generate_series(1, 80) i;
INSERT INTO app.scratch VALUES ('a', '{"x": 1}');
INSERT INTO app.audit (who, msg) VALUES ('yo', 'hola');
REFRESH MATERIALIZED VIEW app.totals;
-- line 292
CREATE DATABASE FMT_db;

-- source: crates/drivers/postgres/tests/cockroach_index_kinds.rs
-- line 64
CREATE SCHEMA app;
CREATE TABLE app.t (id INT8 PRIMARY KEY, a INT8, j JSONB);
CREATE INDEX t_a_ix ON app.t (a);
CREATE INVERTED INDEX t_j_gin ON app.t (j);
-- line 71
CREATE SCHEMA app;
CREATE TABLE app.t (id INT8 PRIMARY KEY, a INT8, j JSONB);
CREATE INDEX t_a_ix ON app.t (a);
CREATE INDEX t_j_gin ON app.t USING gin (j);
-- line 120
CREATE SCHEMA FMT_schema;
-- line 129
create ddl;

-- source: crates/drivers/postgres/tests/cockroach_viewer.rs
-- line 125
CREATE USER dbine_viewer_t;
-- line 127
CREATE USER dbine_nogrant_t;

-- source: crates/drivers/postgres/tests/compare.rs
-- line 72
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal', 'así así');
CREATE DOMAIN app.positivo AS integer DEFAULT 1 NOT NULL CONSTRAINT positivo_ck CHECK (VALUE > 0);
CREATE TYPE app.punto AS (x double precision, y double precision);
CREATE TYPE app.rango_fl AS RANGE (SUBTYPE = double precision);
CREATE SEQUENCE app.folio AS integer START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE app.docs (
    id integer GENERATED BY DEFAULT AS IDENTITY CONSTRAINT docs_pk PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text NOT NULL,
    cuerpo text,
    vigencia int4range,
    sala integer,
    animo app.mood,
    cant app.positivo,
    CONSTRAINT docs_codigo_uq UNIQUE NULLS NOT DISTINCT (codigo) INCLUDE (titulo) WITH (fillfactor = 70),
    CONSTRAINT docs_vigencia_ex EXCLUDE USING gist (vigencia WITH &&) WHERE (sala IS NOT NULL),
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 2)
);
CREATE INDEX docs_titulo_ix ON app.docs (titulo DESC NULLS LAST, lower(cuerpo) text_pattern_ops) INCLUDE (codigo) WITH (fillfactor = 80);
CREATE INDEX docs_fts_ix ON app.docs USING gin (to_tsvector('spanish', titulo || ' ' || coalesce(cuerpo, '')));
CREATE INDEX docs_id_brin ON app.docs USING brin (id) WITH (pages_per_range = 16);
CREATE UNIQUE INDEX docs_sala_ux ON app.docs (sala) NULLS NOT DISTINCT WHERE sala > 0;
CREATE INDEX docs_cuerpo_hash ON app.docs USING hash (cuerpo);
CREATE SEQUENCE app.suelta OWNED BY app.docs.sala;
COMMENT ON TABLE app.docs IS 'Documentos';
COMMENT ON COLUMN app.docs.titulo IS 'Título nuevo';
COMMENT ON COLUMN app.docs.animo IS 'ánimo (columna nueva)';
-- line 103
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal');
CREATE DOMAIN app.positivo AS integer CONSTRAINT positivo_ck CHECK (VALUE >= 0);
CREATE SEQUENCE app.folio AS integer;
CREATE SEQUENCE app.extra;
CREATE TABLE app.docs (
    id integer GENERATED BY DEFAULT AS IDENTITY CONSTRAINT docs_pk PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text NOT NULL,
    cuerpo text,
    vigencia int4range,
    sala integer,
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 0)
);
CREATE UNIQUE INDEX docs_codigo_uq ON app.docs (codigo);
CREATE INDEX docs_titulo_ix ON app.docs (titulo);
CREATE INDEX docs_fts_ix ON app.docs USING gin (to_tsvector('english', titulo));
CREATE INDEX docs_id_brin ON app.docs USING brin (id);
COMMENT ON COLUMN app.docs.titulo IS 'Título viejo';
COMMENT ON COLUMN app.docs.cuerpo IS 'se va';
-- line 126
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal', 'así así');
CREATE TYPE app.punto AS (x FLOAT8, y FLOAT8);
CREATE SEQUENCE app.folio START WITH 100 INCREMENT BY 5;
CREATE TABLE app.docs (
    id INT8 PRIMARY KEY,
    codigo STRING NOT NULL,
    titulo STRING NOT NULL,
    j JSONB,
    animo app.mood,
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 2)
);
CREATE UNIQUE INDEX docs_codigo_uq ON app.docs (codigo) STORING (titulo);
CREATE INDEX docs_titulo_ix ON app.docs (titulo DESC, codigo) STORING (j);
CREATE INVERTED INDEX docs_j_gin ON app.docs (j);
CREATE INDEX docs_lower_ix ON app.docs (lower(titulo)) WHERE codigo > 'a';
-- line 145
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal');
CREATE SEQUENCE app.folio;
CREATE SEQUENCE app.extra;
CREATE TABLE app.docs (
    id INT8 PRIMARY KEY,
    codigo STRING NOT NULL,
    titulo STRING NOT NULL,
    j JSONB,
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 0)
);
CREATE UNIQUE INDEX docs_codigo_uq ON app.docs (codigo);
CREATE INDEX docs_titulo_ix ON app.docs (titulo);
-- line 558
CREATE TYPE "app"."mood" AS ENUM (E'bien', E'mal', E'así así');
-- line 564
CREATE TYPE "app"."punto" AS (
    x double precision,
    y double precision
);
-- line 649
CREATE TYPE "app"."mood" AS ENUM (E'bien', E'mal', E'así así');
-- line 670
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal', 'así así');
CREATE TYPE app.punto AS (x double precision, y double precision);
CREATE SEQUENCE app.folio START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE app.docs (
    id serial CONSTRAINT docs_pk PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text NOT NULL,
    cuerpo text,
    animo app.mood,
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 2)
) WITH (storage_type = ustore);
ALTER TABLE app.docs ADD CONSTRAINT docs_codigo_uq UNIQUE (codigo) INCLUDE (titulo);
CREATE INDEX docs_titulo_ix ON app.docs USING ubtree (titulo DESC, lower(cuerpo)) INCLUDE (codigo) WITH (fillfactor = 80);
CREATE TABLE app.notas (id int PRIMARY KEY, texto text);
CREATE INDEX notas_fts_ix ON app.notas USING gin (to_tsvector('english', texto));
CREATE SYNONYM app.sin_docs FOR app.docs;
-- line 690
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal');
CREATE SEQUENCE app.folio;
CREATE SEQUENCE app.extra;
CREATE TABLE app.docs (
    id serial CONSTRAINT docs_pk PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text NOT NULL,
    cuerpo text,
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 0)
) WITH (storage_type = ustore);
CREATE UNIQUE INDEX docs_codigo_uq ON app.docs (codigo);
CREATE INDEX docs_titulo_ix ON app.docs (titulo);
CREATE TABLE app.notas (id int PRIMARY KEY, texto text);
CREATE SYNONYM app.sin_viejo FOR app.notas;
-- line 752
CREATE SYNONYM "app"."sin_docs" FOR app.docs;
-- line 770
CREATE SCHEMA app;
CREATE DOMAIN app.positivo AS integer DEFAULT 1 CHECK (VALUE > 0);
CREATE SEQUENCE app.folio START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE app.docs (
    id integer GENERATED BY DEFAULT AS IDENTITY,
    codigo varchar(20) NOT NULL,
    titulo varchar(200) NOT NULL,
    cant integer,
    g geometry,
    CONSTRAINT docs_pk PRIMARY KEY (id),
    CONSTRAINT docs_codigo_uq UNIQUE (codigo),
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 2)
);
CREATE INDEX docs_titulo_ix ON app.docs (titulo DESC, codigo);
CREATE HASH INDEX docs_cant_hash ON app.docs (cant);
CREATE SPATIAL INDEX docs_g_sp ON app.docs (g);
-- line 789
CREATE SCHEMA app;
CREATE DOMAIN app.positivo AS integer CHECK (VALUE >= 0);
CREATE SEQUENCE app.folio;
CREATE SEQUENCE app.extra;
CREATE TABLE app.docs (
    id integer GENERATED BY DEFAULT AS IDENTITY,
    codigo varchar(20) NOT NULL,
    titulo varchar(200) NOT NULL,
    cant integer,
    g geometry,
    CONSTRAINT docs_pk PRIMARY KEY (id),
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 0)
);
CREATE UNIQUE INDEX docs_codigo_uq ON app.docs (codigo);
CREATE INDEX docs_titulo_ix ON app.docs (titulo);
-- line 867
CREATE SCHEMA app;
CREATE TYPE app.enteros AS LIST (ELEMENT TYPE = int4);
CREATE TYPE app.par AS (x int4, y text);
CREATE TABLE app.docs (id int NOT NULL, codigo text NOT NULL, titulo text);
CREATE INDEX docs_titulo_ix ON app.docs (titulo, lower(codigo));
CREATE INDEX docs_id_ix ON app.docs (id);
-- line 876
CREATE SCHEMA app;
CREATE TYPE app.enteros AS LIST (ELEMENT TYPE = int8);
CREATE TABLE app.docs (id int NOT NULL, codigo text NOT NULL, titulo text);
CREATE INDEX docs_titulo_ix ON app.docs (titulo);
-- line 938
CREATE TABLE cmp_a.docs (id int PRIMARY KEY, titulo text, cuerpo text, nota text INDEX OFF,
             CONSTRAINT docs_ck CHECK (id > 0), INDEX ft USING FULLTEXT (titulo, cuerpo) WITH (analyzer = 'english'));
         CREATE TABLE cmp_a.nuevos (id int PRIMARY KEY, b text INDEX USING FULLTEXT WITH (analyzer = 'spanish'), c text,
             d text INDEX OFF, INDEX ft USING FULLTEXT (c), CONSTRAINT nuevos_ck CHECK (id < 100), CHECK (length(c) > 1));
         CREATE TABLE cmp_b.docs (id int PRIMARY KEY, titulo text, cuerpo text, nota text INDEX OFF, CONSTRAINT viejo_ck CHECK (id > -1));
-- line 1022
CREATE SCHEMA app;
CREATE TABLE app.docs (id int PRIMARY KEY, a int, b varchar, c varchar);
-- line 1050
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal', 'así así');
CREATE DOMAIN app.positivo AS integer DEFAULT 1 NOT NULL CONSTRAINT positivo_ck CHECK (VALUE > 0);
CREATE TYPE app.punto AS (x double precision, y double precision);
CREATE TYPE app.rango_fl AS RANGE (SUBTYPE = double precision);
CREATE SEQUENCE app.folio AS integer START WITH 100 INCREMENT BY 5 CACHE 10;
CREATE TABLE app.docs (
    id integer GENERATED BY DEFAULT AS IDENTITY CONSTRAINT docs_pk PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text NOT NULL,
    cuerpo text,
    sala integer,
    animo app.mood,
    CONSTRAINT docs_codigo_uq UNIQUE NULLS NOT DISTINCT (codigo) INCLUDE (titulo),
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 2)
);
CREATE INDEX docs_titulo_ix ON app.docs (titulo DESC, lower(cuerpo)) INCLUDE (codigo);
CREATE INDEX docs_sala_hash ON app.docs (sala HASH);
CREATE INDEX docs_fts_ix ON app.docs USING ybgin (to_tsvector('spanish', titulo));
CREATE UNIQUE INDEX docs_sala_ux ON app.docs (sala) WHERE sala > 0;
-- line 1073
CREATE SCHEMA app;
CREATE TYPE app.mood AS ENUM ('bien', 'mal');
CREATE SEQUENCE app.folio AS integer;
CREATE SEQUENCE app.extra;
CREATE TABLE app.docs (
    id integer GENERATED BY DEFAULT AS IDENTITY CONSTRAINT docs_pk PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text NOT NULL,
    cuerpo text,
    sala integer,
    CONSTRAINT docs_codigo_ck CHECK (length(codigo) > 0)
);
CREATE UNIQUE INDEX docs_codigo_uq ON app.docs (codigo);
CREATE INDEX docs_titulo_ix ON app.docs (titulo);
-- line 1149
CREATE SCHEMA app;
CREATE TABLE app.padre (id int PRIMARY KEY, nombre text NOT NULL, CONSTRAINT padre_nombre_ck CHECK (length(nombre) > 0));
CREATE INDEX padre_nombre_ix ON app.padre (nombre);
CREATE TABLE app.hijo (id int CONSTRAINT hijo_pk PRIMARY KEY, padre_id int, nota text, extra text,
    CONSTRAINT hijo_padre_fk FOREIGN KEY (padre_id) REFERENCES app.padre (id),
    CONSTRAINT hijo_nota_ck CHECK (nota <> ''));
CREATE INDEX hijo_nota_ix ON app.hijo (nota);
CREATE INDEX hijo_padre_ix ON app.hijo (padre_id);
CREATE TABLE app.nieto (id int PRIMARY KEY, hijo_id int, CONSTRAINT nieto_hijo_fk FOREIGN KEY (hijo_id) REFERENCES app.hijo (id));
CREATE VIEW app.v1 AS SELECT id, nombre FROM app.padre;
CREATE VIEW app.v2 AS SELECT id FROM app.v1;
CREATE FUNCTION app.audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER marca BEFORE INSERT ON app.hijo FOR EACH ROW EXECUTE FUNCTION app.audit();
CREATE TRIGGER marca BEFORE UPDATE ON app.nieto FOR EACH ROW EXECUTE FUNCTION app.audit();
CREATE FUNCTION app.f(a integer) RETURNS integer LANGUAGE sql AS $$ SELECT a $$;
CREATE FUNCTION app.f(a text) RETURNS integer LANGUAGE sql AS $$ SELECT length(a) $$;
CREATE PROCEDURE app.p() LANGUAGE sql AS $$ SELECT 1 $$;
-- line 1417
CREATE SCHEMA app;
CREATE TABLE app.t (id INT8 NOT NULL, a INT8 NOT NULL, CONSTRAINT t_pk PRIMARY KEY (id));
INSERT INTO app.t VALUES (1, 10), (2, 20);
-- line 1436
ALTER TABLE "app"."t" DROP CONSTRAINT "t_pk";

-- source: crates/drivers/postgres/tests/composite.rs
-- line 73
CREATE SCHEMA dbine_comp;
-- line 76
CREATE TYPE dbine_comp.item AS (product_name text, quantity int);
-- line 81
CREATE TYPE dbine_comp.order_t AS (customer_id bigint, active boolean, items dbine_comp.item[], note text);
-- line 87
CREATE TYPE dbine_comp.misc AS ("a b" text, e int[], j jsonb, big bigint);

-- source: crates/drivers/postgres/tests/create_database.rs
-- line 179
CREATE ROLE dbine_create_owner;
-- line 197
ALTER DATABASE dbine_create_opts IS_TEMPLATE false;
-- line 225
CREATE USER dbine_create_owner PASSWORD 'Dbine@1234';
-- line 244
CREATE ROLE dbine_create_owner;
-- line 262
CREATE ROLE dbine_create_owner;
-- line 281
CREATE USER dbine_create_owner;
-- line 297
CREATE USER dbine_create_owner;

-- source: crates/drivers/postgres/tests/create_schema.rs
-- line 210
CREATE ROLE FMT_x LOGIN NOINHERIT PASSWORD 'Dbine@1234';
-- line 217
CREATE ROLE FMT_x LOGIN NOINHERIT PASSWORD 'FMT_md5';
-- line 222
CREATE USER FMT_x;
-- line 223
CREATE ROLE FMT_x;
-- line 225
CREATE USER FMT_x WITH PASSWORD 'Dbine@1234';
-- line 386
CREATE TABLE FMT_x.FMT_x (id int);

-- source: crates/drivers/postgres/tests/delta.rs
-- line 212
CREATE DATABASE dbine_delta;
-- line 221
CREATE SCHEMA FMT_sch;
                 CREATE TABLE FMT_sch.t (id bigint PRIMARY KEY, name text, amount numeric(12,2), at timestamptz, body text, flag boolean);
                 INSERT INTO FMT_sch.t SELECT i, 'name ' || i, i * 1.25, timestamptz '2024-01-01 00:00+00' + make_interval(secs => i),
                        CASE WHEN i % 10 = 0 THEN NULL ELSE repeat(md5(i::text), 2) END, i % 2 = 0
                 FROM generate_series(1, 1000000) i;
                 ANALYZE FMT_sch.t;
-- line 234
CREATE TABLE d.fired (n int);
         CREATE FUNCTION d.log() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO d.fired VALUES (1); RETURN NULL; END $$;
         CREATE TRIGGER t_log AFTER INSERT OR UPDATE OR DELETE ON d.t FOR EACH ROW EXECUTE FUNCTION d.log();

-- source: crates/drivers/postgres/tests/dependents.rs
-- line 144
CREATE TABLE dbine_s.clientes (id int PRIMARY KEY, nombre text, email text UNIQUE);
-- line 145
CREATE SEQUENCE dbine_s.seq_ped;
-- line 146
CREATE FUNCTION dbine_s.positivo(n numeric) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT n >= 0';
-- line 147
CREATE TABLE dbine_s.pedidos (id int PRIMARY KEY DEFAULT nextval('dbine_s.seq_ped'),
            cliente_id int REFERENCES dbine_s.clientes (id), total numeric CHECK (dbine_s.positivo(total)));
-- line 149
CREATE INDEX ix_clientes_nombre ON dbine_s.clientes (nombre);
-- line 150
CREATE INDEX ix_pedidos_positivo ON dbine_s.pedidos ((dbine_s.positivo(total)));
-- line 151
CREATE VIEW dbine_s.v_clientes AS SELECT id, nombre FROM dbine_s.clientes;
-- line 152
CREATE VIEW dbine_s.v_de_vista AS SELECT nombre FROM dbine_s.v_clientes;
-- line 153
CREATE MATERIALIZED VIEW dbine_s.mv_ids AS SELECT id FROM dbine_s.clientes;
-- line 154
CREATE FUNCTION dbine_s.f_atomic() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT count(*)::int FROM dbine_s.clientes; END;
-- line 155
CREATE FUNCTION dbine_s.f_plpgsql() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT count(*) FROM dbine_s.clientes); END $$;
-- line 156
CREATE FUNCTION dbine_s.f_dinamica() RETURNS int LANGUAGE plpgsql AS $$ BEGIN EXECUTE 'SELECT count(*) FROM dbine_s.clientes'; RETURN 1; END $$;
-- line 157
CREATE FUNCTION dbine_s.f_fila(c dbine_s.clientes) RETURNS int LANGUAGE sql AS 'SELECT 1';
-- line 158
CREATE FUNCTION dbine_s.f_ajena() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$;
-- line 159
CREATE FUNCTION dbine_s.trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
-- line 160
CREATE TRIGGER t_clientes BEFORE INSERT ON dbine_s.clientes FOR EACH ROW EXECUTE FUNCTION dbine_s.trg();
-- line 161
CREATE TABLE dbine_s.hijo (extra int) INHERITS (dbine_s.clientes);
-- line 162
ALTER TABLE dbine_s.clientes ENABLE ROW LEVEL SECURITY;
-- line 163
CREATE POLICY pol_nombre ON dbine_s.clientes USING (nombre IS NOT NULL);
-- line 164
ALTER TABLE dbine_s.pedidos ENABLE ROW LEVEL SECURITY;
-- line 165
CREATE POLICY pol_ped ON dbine_s.pedidos USING (EXISTS (SELECT 1 FROM dbine_s.clientes c WHERE c.id = cliente_id));
-- line 166
CREATE TABLE dbine_s.otra (id int, calc int GENERATED ALWAYS AS (dbine_s.positivo(id)::int) STORED);
-- line 389
CREATE SCHEMA FMT_sch;

-- source: crates/drivers/postgres/tests/fk_jump.rs
-- line 147
CREATE SCHEMA dbine_fk;
-- line 148
CREATE TABLE dbine_fk."Pedidos" (region text, num int, cliente text, PRIMARY KEY (region, num));
-- line 149
CREATE TABLE dbine_fk.lineas (id int PRIMARY KEY, p_num int, p_region text, FOREIGN KEY (p_region, p_num) REFERENCES dbine_fk."Pedidos" (region, num));
-- line 150
INSERT INTO dbine_fk."Pedidos" VALUES ('sur', 1, 'Ana'), ('sur', 2, 'Beto'), ('norte', 1, 'Carla');
-- line 151
INSERT INTO dbine_fk.lineas VALUES (10, 1, 'sur'), (11, 1, 'sur'), (12, 1, 'norte'), (13, NULL, NULL);

-- source: crates/drivers/postgres/tests/functions.rs
-- line 115
CREATE SCHEMA dbine_fn;
         CREATE FUNCTION dbine_fn.net_price(x numeric) RETURNS numeric LANGUAGE sql AS 'SELECT x * 2';
-- line 299
CREATE FUNCTION doc.dbine_fn_next(integer) RETURNS integer LANGUAGE JAVASCRIPT AS 'function dbine_fn_next(a) { return a + 1; }';
-- line 340
CREATE FUNCTION dbine_fn_add(a int, b varchar, c double precision) RETURNS int LANGUAGE sql AS 'select a + length(b)';
-- line 378
CREATE ALIAS dbine_fn_abs FOR 'java.lang.Math.abs(int)';

-- source: crates/drivers/postgres/tests/health.rs
-- line 88
CREATE TABLE clientes (id int PRIMARY KEY);
-- line 90
CREATE TABLE pedidos (id int, cliente_id int REFERENCES clientes(id)) WITH (autovacuum_enabled = off);
-- line 91
CREATE INDEX ix_a ON pedidos (id);
-- line 92
CREATE INDEX ix_b ON pedidos (id);
-- line 96
INSERT INTO pedidos SELECT g, NULL FROM generate_series(1, 5000) g;
-- line 101
CREATE TABLE codigos (v int);
-- line 102
INSERT INTO codigos VALUES (1), (1);
-- line 105
CREATE UNIQUE INDEX CONCURRENTLY ux_codigos ON codigos (v);
-- line 109
CREATE TABLE tickets (id serial PRIMARY KEY);
-- line 249
CREATE TABLE clientes (id INT PRIMARY KEY);
-- line 252
CREATE TABLE pedidos (id INT, cliente_id INT REFERENCES clientes(id));
-- line 255
CREATE INDEX ix_a ON pedidos (id);
-- line 256
CREATE INDEX ix_b ON pedidos (id);

-- source: crates/drivers/postgres/tests/index_toggle.rs
-- line 69
CREATE SCHEMA dbine_tg;
-- line 70
CREATE TABLE dbine_tg."Pedidos" (id int PRIMARY KEY, fecha date, INDEX ix_fecha (fecha));
-- line 73
INSERT INTO dbine_tg."Pedidos" VALUES (1, '2026-01-02'), (2, '2026-03-04');
-- line 107
INSERT INTO dbine_tg."Pedidos" VALUES (3, '2026-05-06');

-- source: crates/drivers/postgres/tests/index_usage.rs
-- line 99
CREATE SCHEMA dbine_iu;
-- line 100
CREATE TABLE dbine_iu.parent (id int PRIMARY KEY);
-- line 101
INSERT INTO dbine_iu.parent VALUES (1), (2);
-- line 104
CREATE TABLE dbine_iu.t (id int CONSTRAINT t_pk PRIMARY KEY, a int, b int, c int,
                                  p int CONSTRAINT fk_t_parent REFERENCES dbine_iu.parent (id));
-- line 110
CREATE INDEX ix_seeked ON dbine_iu.t (a) INCLUDE (c);
-- line 115
CREATE INDEX ix_untouched ON dbine_iu.t (b DESC) WHERE b > 0;
-- line 118
CREATE INDEX ix_idle ON dbine_iu.t (p);
-- line 119
INSERT INTO dbine_iu.t (id, a, b, c, p) SELECT g, g % 50, g, g, 1 + g % 2 FROM generate_series(1, 500) AS g;
-- line 292
CREATE EXTENSION IF NOT EXISTS timescaledb;
-- line 294
CREATE SCHEMA dbine_iu;
-- line 297
CREATE TABLE dbine_iu.m (ts timestamptz NOT NULL, dev int, v float8);
-- line 305
CREATE INDEX m_dev ON dbine_iu.m (dev);
-- line 306
CREATE INDEX m_v ON dbine_iu.m (v);
-- line 307
INSERT INTO dbine_iu.m SELECT '2026-01-01'::timestamptz + g * interval '1 hour', g % 10, g FROM generate_series(1, 200) AS g;
-- line 408
CREATE SCHEMA dbine_iu;
-- line 409
CREATE TABLE dbine_iu.parent (id int PRIMARY KEY);
-- line 410
CREATE TABLE dbine_iu.t (id int CONSTRAINT t_pk PRIMARY KEY, a int, b int, p int CONSTRAINT fk_t_parent REFERENCES dbine_iu.parent (id));
-- line 411
CREATE INDEX ix_a ON dbine_iu.t (a);
-- line 412
CREATE INDEX ix_b ON dbine_iu.t (b DESC) WHERE b > 0;
-- line 413
INSERT INTO dbine_iu.t (id, a, b) SELECT g, g, g FROM generate_series(1, 100) AS g;
-- line 432
CREATE SCHEMA dbine_iu;
-- line 433
CREATE TABLE dbine_iu.t (id int CONSTRAINT t_pk PRIMARY KEY, a int, b int) DISTRIBUTED BY (id);
-- line 434
CREATE INDEX ix_a ON dbine_iu.t (a);
-- line 435
INSERT INTO dbine_iu.t SELECT g, g, g FROM generate_series(1, 100) AS g;
-- line 454
CREATE SCHEMA dbine_iu;
-- line 455
CREATE TABLE dbine_iu.t (id int, a int);
-- line 456
CREATE INDEX ix_a ON dbine_iu.t (a);
-- line 475
CREATE SCHEMA dbine_iu;
-- line 476
CREATE TABLE dbine_iu.t (id int PRIMARY KEY, a int);
-- line 477
CREATE INDEX ix_a ON dbine_iu.t (a);
-- line 499
CREATE TABLE dbine_iu.t (id int PRIMARY KEY, a text, INDEX ft_a USING FULLTEXT (a));
-- line 517
CREATE SCHEMA dbine_iu;
-- line 518
CREATE TABLE dbine_iu.parent (id int PRIMARY KEY);
-- line 519
CREATE TABLE dbine_iu.t (id int CONSTRAINT t_pk PRIMARY KEY, a int, p int CONSTRAINT fk_t_parent REFERENCES dbine_iu.parent (id));
-- line 520
CREATE INDEX ix_a ON dbine_iu.t (a);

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
-- line 344
DROP TABLE IF EXISTS dbine_plan_b; DROP TABLE IF EXISTS dbine_plan_a;
-- line 350
CREATE TABLE dbine_plan_a (id int PRIMARY KEY, g int);
         CREATE TABLE dbine_plan_b (id int PRIMARY KEY, a_id int);
         INSERT INTO dbine_plan_a SELECT i, i % 10 FROM generate_series(1, 2000) i;
         INSERT INTO dbine_plan_b SELECT i, i % 100 FROM generate_series(1, 500) i;
-- line 361
SELECT a.g, count(*) FROM dbine_plan_a a JOIN dbine_plan_b b ON b.a_id = a.id GROUP BY a.g;
         DELETE FROM dbine_plan_b WHERE id < 100;
-- line 374
SELECT count(*) FROM dbine_plan_b;
-- line 383
SELECT count(*) FROM dbine_plan_a WHERE g = 3; DELETE FROM dbine_plan_b WHERE id <= 100; SELECT count(*) FROM dbine_plan_b;
-- line 412
DROP TABLE dbine_plan_b; DROP TABLE dbine_plan_a;
-- line 476
DROP MATERIALIZED VIEW IF EXISTS dbine_t.mv_items;
-- line 477
DROP VIEW IF EXISTS dbine_t.v_items;
-- line 478
DROP TABLE IF EXISTS dbine_t.items;
-- line 487
CREATE TABLE dbine_t.items (id integer PRIMARY KEY, name varchar(40), price double precision);
-- line 488
INSERT INTO dbine_t.items (id, name, price) VALUES (1, 'a', 1.5), (2, 'b', 2), (3, 'c', NULL);
-- line 489
REFRESH TABLE dbine_t.items;
-- line 492
CREATE SCHEMA IF NOT EXISTS dbine_t;
-- line 493
CREATE TABLE dbine_t.items (id integer PRIMARY KEY, name varchar, price double precision);
-- line 494
INSERT INTO dbine_t.items (id, name, price) VALUES (1, 'a', 1.5), (2, 'b', 2), (3, 'c', NULL);
-- line 498
CREATE SCHEMA IF NOT EXISTS dbine_t;
-- line 499
CREATE TABLE dbine_t.items (id integer NOT NULL, name varchar(40), price double precision);
-- line 500
INSERT INTO dbine_t.items (id, name, price) VALUES (1, 'a', 1.5), (2, 'b', 2), (3, 'c', NULL);
-- line 503
CREATE VIEW dbine_t.v_items AS SELECT id, name FROM dbine_t.items;
-- line 506
CREATE MATERIALIZED VIEW dbine_t.mv_items AS SELECT count(*) AS n FROM dbine_t.items;
-- line 586
SELECT * FROM generate_series(1, 10);
-- line 596
SELECT name, count(*) FROM dbine_t.items WHERE id > 1 GROUP BY name;
-- line 607
SELECT count(*) FROM dbine_t.items;
-- line 874
SELECT DBINE_SLEEP(600), 1 AS FMT_marker_slow;
-- line 875
SELECT 2 AS FMT_marker_slow;
-- line 876
SELECT pg_sleep(0.6), 1 AS FMT_marker_slow;
-- line 878
SELECT 1 AS FMT_marker_fast;
-- line 884
CREATE ALIAS IF NOT EXISTS DBINE_SLEEP FOR 'java.lang.Thread.sleep(long)';

-- source: crates/drivers/postgres/tests/jobs.rs
-- line 397
CREATE ROLE dbine_test_jobs_role LOGIN PASSWORD 'dbine_test_pw';
-- line 558
CREATE TASK dbine_test_jobs_task SCHEDULE '1 second' AS 'SELECT 1';
-- line 563
CREATE TASK dbine_test_jobs_task_fail SCHEDULE '1 second' AS 'SELECT 1/0';
-- line 616
CREATE ROLE dbine_test_jobs_role LOGIN;
-- line 620
CREATE TASK dbine_test_jobs_shared SCHEDULE '0 3 * * *' USER dbine_test_jobs_role AS 'SELECT 2';
-- line 626
CREATE TASK dbine_test_jobs_shared SCHEDULE '0 4 * * *' AS 'SELECT 1';
-- line 701
CREATE TABLE dbine_test_jobs_log (t timestamp);
-- line 709
insert into dbine_test_jobs_log values (sysdate);
-- line 717
insert into dbine_test_jobs_missing values (1);
-- line 739
insert into dbine_test_jobs_log values (sysdate);
-- line 958
INSERT INTO pgagent.pga_exception (jexscid, jexdate, jextime)
                 SELECT jscid, DATE '2026-12-05', NULL FROM pgagent.pga_schedule WHERE jscjobid = FMT_jid;
-- line 1021
ALTER SYSTEM RESET timescaledb.enable_job_execution_logging;
-- line 1047
CREATE EXTENSION IF NOT EXISTS timescaledb;
-- line 1061
ALTER SYSTEM SET timescaledb.enable_job_execution_logging = on;
-- line 1068
CREATE PROCEDURE public.dbine_test_jobs_proc(job_id int, config jsonb) LANGUAGE plpgsql AS $$
             BEGIN
               IF (config ->> 'fail')::boolean THEN RAISE EXCEPTION 'dbine_test_jobs boom'; END IF;
               PERFORM pg_sleep(coalesce((config ->> 'sleep')::float, 0.2));
             END $$;
-- line 1100
CREATE TABLE public.dbine_test_jobs_ht (t timestamptz NOT NULL, v int);
             SELECT create_hypertable('public.dbine_test_jobs_ht', 't');
             SELECT add_retention_policy('public.dbine_test_jobs_ht', drop_after => interval '30 days');
-- line 1407
CREATE TABLE defaultdb.dbine_test_jobs_t (id INT PRIMARY KEY);
-- line 1414
CREATE SCHEDULE dbine_test_jobs_backup FOR BACKUP TABLE defaultdb.dbine_test_jobs_t
             INTO 'userfile:///dbine_test_jobs_backup' RECURRING '@hourly' FULL BACKUP '@daily';
-- line 1420
CREATE SCHEDULE dbine_test_jobs_cf FOR CHANGEFEED TABLE defaultdb.dbine_test_jobs_t
             INTO 'null://' WITH initial_scan = 'only' RECURRING '@daily';
-- line 1426
CREATE CHANGEFEED FOR TABLE defaultdb.dbine_test_jobs_t INTO 'null://';
-- line 1687
CREATE TABLE dbine_test_jobs_log (t timestamp, src text);
-- line 1901
CREATE TABLE dbine_test_jobs_log (t timestamp, src text);

-- source: crates/drivers/postgres/tests/lineage_graph.rs
-- line 128
CREATE SCHEMA FMT_sch;
-- line 132
CREATE TABLE FMT_sch.clientes (id int PRIMARY KEY, nombre text);
                 CREATE TABLE FMT_sch.pedidos (id int PRIMARY KEY, cliente_id int REFERENCES FMT_sch.clientes(id), total numeric);
                 CREATE TABLE FMT_sch.aislada (id int);
                 CREATE VIEW FMT_sch.v_ventas AS SELECT p.id, c.nombre FROM FMT_sch.pedidos p JOIN FMT_sch.clientes c ON c.id = p.cliente_id;
                 CREATE MATERIALIZED VIEW FMT_sch.mv_ventas AS SELECT * FROM FMT_sch.v_ventas;
                 CREATE FUNCTION FMT_sch.total_cliente(int) RETURNS numeric LANGUAGE plpgsql AS $$
                   BEGIN
                     RETURN (SELECT sum(total) FROM FMT_sch.pedidos WHERE cliente_id = $1);
                   END $$;
                 CREATE FUNCTION FMT_sch.cuenta() RETURNS bigint LANGUAGE plpgsql AS $$
                   BEGIN
                     RETURN (SELECT count(*) FROM FMT_sch.v_ventas);
                   END $$;
                 CREATE FUNCTION FMT_sch.trg_fn() RETURNS trigger LANGUAGE plpgsql AS $$
                   BEGIN RETURN NEW; END $$;
                 CREATE TRIGGER trg_pedidos BEFORE INSERT ON FMT_sch.pedidos
                   FOR EACH ROW EXECUTE FUNCTION FMT_sch.trg_fn();
                 CREATE TABLE FMT_sch.con_default (id int DEFAULT FMT_sch.cuenta()::int);
                 CREATE TABLE FMT_sch.hija () INHERITS (FMT_sch.clientes);
-- line 224
CREATE SCHEMA FMT_sch;
-- line 237
CREATE SERVER FMT_srv FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host 'otro.host', port '5432', dbname 'remota');
                 CREATE FOREIGN TABLE FMT_sch.remota (id int) SERVER FMT_srv OPTIONS (schema_name 'public', table_name 'datos');
                 CREATE TABLE FMT_sch.local (id int);
                 CREATE VIEW FMT_sch.v AS SELECT * FROM FMT_sch.remota;
-- line 282
CREATE SCHEMA FMT_sch;
-- line 286
CREATE TABLE FMT_sch.clientes (id INT PRIMARY KEY, nombre STRING);
                 CREATE TABLE FMT_sch.pedidos (id INT PRIMARY KEY, cliente_id INT REFERENCES FMT_sch.clientes(id));
                 CREATE VIEW FMT_sch.v_ventas AS SELECT p.id, c.nombre FROM FMT_sch.pedidos p JOIN FMT_sch.clientes c ON c.id = p.cliente_id;
                 CREATE VIEW FMT_sch.v_doble AS SELECT * FROM FMT_sch.v_ventas;
-- line 334
CREATE SCHEMA FMT_sch;
-- line 338
CREATE TABLE FMT_sch.t (id int);
                 CREATE PROCEDURE FMT_sch.carga() LANGUAGE sql AS $$ SELECT 1 $$;
                 SELECT cron.schedule('FMT_job', '0 3 * * *', 'CALL FMT_sch.carga()');

-- source: crates/drivers/postgres/tests/lineage_jobs.rs
-- line 78
CREATE DATABASE dbine_test_lj_db;
-- line 81
CREATE PROCEDURE public.dbine_test_lj_carga() LANGUAGE sql AS $$ SELECT 1 $$;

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
-- line 335
CREATE VIEW dbine_pages.v%s AS SELECT 1 AS a;
-- line 343
CREATE SCHEMA dbine_pages;
-- line 346
CREATE TABLE dbine_pages.the_table (a int);

-- source: crates/drivers/postgres/tests/permissions.rs
-- line 111
CREATE ROLE dbine_perm_lim LOGIN PASSWORD 'pw';
-- line 115
CREATE ROLE dbine_perm_opt LOGIN PASSWORD 'pw' CREATEDB CREATEROLE IN ROLE pg_monitor, pg_signal_backend;
-- line 118
CREATE DATABASE dbine_perm_db OWNER dbine_perm_opt;
-- line 131
CREATE sobre la base;
-- line 180
CREATE USER dbine_perm_lim;
-- line 183
CREATE USER dbine_perm_opt WITH CREATEDB CREATEROLE;
-- line 193
CREATE DATABASE dbine_perm_db;
-- line 196
ALTER DATABASE dbine_perm_db OWNER TO dbine_perm_opt;
-- line 209
CREATE sobre la base;
-- line 251
CREATE USER DBINE_PERM_LIM PASSWORD 'pw';
-- line 285
CREATE USER dbine_perm_lim PASSWORD 'Dbine@1234';
-- line 329
CREATE ROLE dbine_perm_lim;

-- source: crates/drivers/postgres/tests/properties.rs
-- line 211
CREATE ROLE dbine_props_owner;
-- line 215
ALTER DATABASE dbine_props IS_TEMPLATE false;
-- line 252
CREATE ROLE dbine_props_owner;
-- line 256
ALTER DATABASE dbine_props IS_TEMPLATE false;
-- line 269
CREATE ROLE dbine_props_owner;
-- line 293
CREATE USER dbine_props_owner PASSWORD 'Dbine@1234';
-- line 316
CREATE USER dbine_props_owner;
-- line 340
CREATE USER dbine_props_owner;
-- line 357
CREATE ROLE dbine_props_owner;

-- source: crates/drivers/postgres/tests/read_only.rs
-- line 84
CREATE TABLE dbine_ro_t (id int PRIMARY KEY, name text);
-- line 89
INSERT INTO dbine_ro_t VALUES (1, 'uno'), (2, 'dos'), (3, 'tres');
-- line 185
INSERT INTO dbine_ro_t VALUES (4, 'cuatro');
-- line 196
INSERT INTO dbine_ro_t VALUES (5, 'cinco');
-- line 208
INSERT INTO dbine_ro_t VALUES (6, 'seis');
-- line 295
CREATE OR REPLACE FUNCTION dbine_ro_t_w() RETURNS int LANGUAGE plpgsql AS $$ BEGIN INSERT INTO dbine_ro_t VALUES (99, 'w'); RETURN 1; END $$;
-- line 308
CREATE OR REPLACE FUNCTION dbine_ro_t_w() RETURNS INT LANGUAGE SQL AS $$ INSERT INTO dbine_ro_t VALUES (99, 'w') RETURNING id $$;

-- source: crates/drivers/postgres/tests/references.rs
-- line 207
CREATE SCHEMA FMT_sch;
-- line 209
CREATE TABLE dbine_s.clientes (id serial PRIMARY KEY, nombre text);
-- line 210
CREATE SEQUENCE dbine_s.seq_ped;
-- line 211
CREATE FUNCTION dbine_s.positivo(x int) RETURNS boolean LANGUAGE sql IMMUTABLE RETURN x > 0;
-- line 212
CREATE TABLE dbine_s.pedidos (id int PRIMARY KEY DEFAULT nextval('dbine_s.seq_ped'),
            cliente_id int REFERENCES dbine_s.clientes (id), total numeric CHECK (dbine_s.positivo(total::int)));
-- line 214
CREATE INDEX ix_pedidos_positivo ON dbine_s.pedidos ((dbine_s.positivo(cliente_id)));
-- line 215
CREATE VIEW dbine_s.v_pedidos AS
           SELECT p.id, c.nombre, dbine_s.positivo(p.id) AS ok
           FROM dbine_s.pedidos p JOIN dbine_s.clientes c ON c.id = p.cliente_id;
-- line 218
CREATE MATERIALIZED VIEW dbine_s.mv_pedidos AS SELECT * FROM dbine_s.v_pedidos;
-- line 219
CREATE FUNCTION dbine_s.contar() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM dbine_s.v_pedidos; END;
-- line 220
CREATE FUNCTION dbine_s.listar() RETURNS SETOF dbine_s.pedidos LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM 1 FROM dbine_s.clientes;
           RETURN QUERY SELECT * FROM dbine_s.pedidos;
         END $$;
-- line 225
CREATE FUNCTION dbine_s.auditar() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO dbine_s.clientes (nombre) VALUES ('x'); RETURN NEW; END $$;
-- line 227
CREATE TRIGGER trg_pedidos AFTER INSERT ON dbine_s.pedidos FOR EACH ROW
           WHEN (dbine_s.positivo(NEW.id)) EXECUTE FUNCTION dbine_s.auditar();
-- line 229
CREATE TABLE dbine_s.ventas (id int, dia date) PARTITION BY RANGE (dia);
-- line 230
CREATE TABLE dbine_s.ventas_2026 PARTITION OF dbine_s.ventas FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
-- line 235
CREATE DATABASE FMT_remote;
-- line 239
CREATE TABLE public.remota (id int, valor text);
-- line 242
CREATE EXTENSION postgres_fdw SCHEMA FMT_sch;
-- line 247
CREATE SERVER FMT_server FOREIGN DATA WRAPPER postgres_fdw
                 OPTIONS (host 'localhost', port '5432', dbname 'FMT_remote');
-- line 255
CREATE FOREIGN TABLE FMT_sch.ft_remota (id int, valor text) SERVER FMT_server
                 OPTIONS (schema_name 'public', table_name 'remota');
-- line 262
CREATE VIEW FMT_sch.v_remota AS SELECT id FROM FMT_sch.ft_remota;
-- line 476
CREATE SCHEMA FMT_sch;
-- line 478
CREATE TABLE dbine_s.clientes (id int PRIMARY KEY, nombre text);
-- line 479
CREATE SEQUENCE dbine_s.seq_ped;
-- line 480
CREATE TABLE dbine_s.pedidos (id int PRIMARY KEY DEFAULT nextval('dbine_s.seq_ped'),
                cliente_id int REFERENCES dbine_s.clientes (id), total numeric);
-- line 482
CREATE VIEW dbine_s.v_pedidos AS
               SELECT p.id, c.nombre FROM dbine_s.pedidos p JOIN dbine_s.clientes c ON c.id = p.cliente_id;
-- line 484
CREATE FUNCTION dbine_s.contar() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM dbine_s.v_pedidos';
-- line 485
CREATE FUNCTION dbine_s.auditar() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
-- line 486
CREATE TRIGGER trg_pedidos AFTER INSERT ON dbine_s.pedidos FOR EACH ROW EXECUTE PROCEDURE dbine_s.auditar();
-- line 558
CREATE SCHEMA FMT_sch;
-- line 560
CREATE TABLE dbine_s.clientes (id INT PRIMARY KEY, nombre STRING);
-- line 561
CREATE SEQUENCE dbine_s.seq_ped;
-- line 562
CREATE TABLE dbine_s.pedidos (id INT PRIMARY KEY DEFAULT nextval('dbine_s.seq_ped'),
            cliente_id INT REFERENCES dbine_s.clientes (id), total DECIMAL);
-- line 564
CREATE FUNCTION dbine_s.positivo(x INT) RETURNS BOOL LANGUAGE SQL IMMUTABLE AS $$ SELECT x > 0 $$;
-- line 565
CREATE VIEW dbine_s.v_pedidos AS
           SELECT p.id, c.nombre, dbine_s.positivo(p.id) AS ok
           FROM dbine_s.pedidos p JOIN dbine_s.clientes c ON c.id = p.cliente_id;
-- line 568
CREATE MATERIALIZED VIEW dbine_s.mv_pedidos AS SELECT * FROM dbine_s.v_pedidos;
-- line 569
CREATE FUNCTION dbine_s.contar() RETURNS INT LANGUAGE SQL AS $$ SELECT count(*)::INT FROM dbine_s.v_pedidos $$;
-- line 573
CREATE DATABASE FMT_other;
-- line 576
CREATE TABLE FMT_other.public.remota (id INT PRIMARY KEY);
-- line 581
CREATE VIEW FMT_sch.v_remota AS SELECT id FROM FMT_other.public.remota;
-- line 689
CREATE SCHEMA FMT_sch;
-- line 691
CREATE TABLE dbine_s.clientes (id int, nombre text);
-- line 692
CREATE TABLE dbine_s.pedidos (id int, cliente_id int);
-- line 693
CREATE VIEW dbine_s.v_pedidos AS SELECT p.id, c.nombre FROM dbine_s.pedidos p JOIN dbine_s.clientes c ON c.id = p.cliente_id;
-- line 694
CREATE MATERIALIZED VIEW dbine_s.mv_pedidos AS SELECT count(*) AS n FROM dbine_s.v_pedidos;
-- line 698
CREATE DATABASE FMT_other;
-- line 699
CREATE TABLE FMT_other.public.remota (id int);
-- line 702
CREATE VIEW FMT_sch.v_remota AS SELECT id FROM FMT_other.public.remota;
-- line 750
CREATE SCHEMA FMT_sch;
-- line 752
CREATE TABLE dbine_s.clientes (id int, nombre varchar);
-- line 753
CREATE TABLE dbine_s.pedidos (id int, cliente_id int);
-- line 754
CREATE VIEW dbine_s.v_pedidos AS SELECT p.id, c.nombre FROM dbine_s.pedidos p JOIN dbine_s.clientes c ON c.id = p.cliente_id;
-- line 755
CREATE MATERIALIZED VIEW dbine_s.mv_pedidos AS SELECT count(*) AS n FROM dbine_s.v_pedidos;
-- line 756
CREATE SINK dbine_s.snk FROM dbine_s.mv_pedidos WITH (connector = 'blackhole');
-- line 757
CREATE SOURCE dbine_s.src_gen (id int) WITH (connector = 'datagen', fields.id.kind = 'sequence',
               fields.id.start = '1', fields.id.end = '10') FORMAT PLAIN ENCODE JSON;
-- line 759
CREATE MATERIALIZED VIEW dbine_s.mv_gen AS SELECT id FROM dbine_s.src_gen;

-- source: crates/drivers/postgres/tests/rename.rs
-- line 224
CREATE SCHEMA rn_live;
-- line 225
CREATE TABLE rn_live.t (id int PRIMARY KEY, pepe int CONSTRAINT ck_pepe CHECK (pepe > 0));
-- line 226
CREATE INDEX ix_pepe ON rn_live.t (pepe);
-- line 227
CREATE TABLE rn_live.t2 (id int PRIMARY KEY, tid int CONSTRAINT fk_t REFERENCES rn_live.t (id));
-- line 228
CREATE VIEW rn_live.v AS SELECT id, pepe FROM rn_live.t;
-- line 229
CREATE MATERIALIZED VIEW rn_live.mv AS SELECT count(*) AS n FROM rn_live.t;
-- line 230
CREATE FUNCTION rn_live.f_pepe(p int) RETURNS bigint LANGUAGE plpgsql AS $$
BEGIN
  RETURN (SELECT count(*) FROM rn_live.t WHERE t.pepe = p);
END $$;
-- line 231
CREATE FUNCTION rn_live.f_pepe(p int, q int) RETURNS bigint LANGUAGE sql AS $$ SELECT p::bigint + q $$;
-- line 232
CREATE FUNCTION rn_live.f_dyn() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
  EXECUTE 'SELECT count(*) FROM rn_live.t' INTO n;
  RETURN n;
END $$;
-- line 233
CREATE TABLE rn_live.other (id int PRIMARY KEY, pepe int);
-- line 234
CREATE FUNCTION rn_live.f_other() RETURNS bigint LANGUAGE sql AS $$ SELECT count(*) FROM rn_live.other WHERE pepe > 0 $$;
-- line 235
CREATE FUNCTION rn_live.tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
-- line 236
CREATE TRIGGER tg BEFORE INSERT ON rn_live.t FOR EACH ROW EXECUTE FUNCTION rn_live.tf();
-- line 237
CREATE SEQUENCE rn_live.sq;
-- line 238
CREATE TYPE rn_live.mood AS ENUM ('a', 'b');
-- line 239
CREATE DOMAIN rn_live.pos AS int CHECK (VALUE > 0);
-- line 240
CREATE PROCEDURE rn_live.p_load(n int) LANGUAGE plpgsql AS $$ BEGIN INSERT INTO rn_live.t VALUES (n, n); END $$;
-- line 241
INSERT INTO rn_live.t VALUES (1, 1), (2, 1);
-- line 242
INSERT INTO rn_live.t2 VALUES (1, 1);
-- line 243
INSERT INTO rn_live.other VALUES (1, 5);
-- line 290
ALTER TABLE "rn_live"."t" RENAME TO "T_Nueva";
-- line 521
CREATE SCHEMA rn_live;
-- line 522
CREATE TABLE rn_live.t (id INT PRIMARY KEY, pepe INT CONSTRAINT ck_pepe CHECK (pepe > 0));
-- line 523
CREATE INDEX ix_pepe ON rn_live.t (pepe);
-- line 524
CREATE TABLE rn_live.t2 (id INT PRIMARY KEY, tid INT CONSTRAINT fk_t REFERENCES rn_live.t (id));
-- line 525
CREATE VIEW rn_live.v AS SELECT id, pepe FROM rn_live.t;
-- line 526
CREATE FUNCTION rn_live.f_pepe(p INT) RETURNS INT LANGUAGE SQL AS $$ SELECT count(*)::INT FROM rn_live.t WHERE t.pepe = p $$;
-- line 527
CREATE TABLE rn_live.other (id INT PRIMARY KEY, pepe INT);
-- line 528
CREATE FUNCTION rn_live.f_other() RETURNS INT LANGUAGE SQL AS $$ SELECT count(*)::INT FROM rn_live.other WHERE pepe > 0 $$;
-- line 529
INSERT INTO rn_live.t VALUES (1, 1), (2, 1);
-- line 530
INSERT INTO rn_live.t2 VALUES (1, 1);
-- line 605
CREATE TABLE rn_live.solo (a INT);
-- line 607
ALTER TABLE rn_live.solo RENAME TO t_tres;
-- line 677
CREATE SCHEMA rn_live;
-- line 678
CREATE TABLE rn_live.t (id INT, pepe INT);
-- line 679
CREATE VIEW rn_live.v AS SELECT id, pepe FROM rn_live.t;
-- line 680
CREATE MATERIALIZED VIEW rn_live.mv AS SELECT count(*) AS n FROM rn_live.v;
-- line 681
INSERT INTO rn_live.t VALUES (1, 1);
-- line 759
CREATE TABLE FMT_schema.rn_t (id INT PRIMARY KEY, pepe INT);
-- line 764
CREATE VIEW FMT_schema.rn_v AS SELECT id, pepe FROM FMT_schema.rn_t;
-- line 767
INSERT INTO FMT_schema.rn_t VALUES (1, 1);
-- line 857
CREATE DATABASE FMT_old;
-- line 865
INSERT INTO rn_t (id, name) VALUES (1, 'uno');
-- line 935
CREATE TABLE rn_t (id int PRIMARY KEY, name text);
-- line 946
CREATE TABLE rn_t (id INT PRIMARY KEY, name STRING);

-- source: crates/drivers/postgres/tests/scheduler.rs
-- line 318
INSERT INTO cron.job_run_details (jobid, runid, job_pid, database, username, command, status, start_time, end_time)
                 VALUES (FMT_n, nextval('cron.runid_seq'), 1, current_database(), current_user, 'SELECT 2', 'succeeded', now(), now());
-- line 389
CREATE ROLE dbine_test_sched_user LOGIN PASSWORD 'pw_sched_1'; GRANT USAGE ON SCHEMA cron TO dbine_test_sched_user;
-- line 623
INSERT INTO pgagent.pga_joblog (jlgjobid, jlgstatus, jlgstart, jlgduration) VALUES (FMT_n, 's', now(), interval '1 second');
             INSERT INTO pgagent.pga_jobsteplog (jsljlgid, jsljstid, jslstatus, jslresult, jslstart, jslduration, jsloutput)
               SELECT currval(pg_get_serial_sequence('pgagent.pga_joblog', 'jlgid')), jstid, 's', 0, now(), interval '1 second', ''
               FROM pgagent.pga_jobstep WHERE jstjobid = FMT_n LIMIT 1;
-- line 650
CREATE TABLE dbine_test_sched_ht (t timestamptz NOT NULL, v int);
SELECT create_hypertable('dbine_test_sched_ht', 't');
CREATE INDEX dbine_test_sched_ix ON dbine_test_sched_ht (v, t);
ALTER TABLE dbine_test_sched_ht SET (timescaledb.compress);
CREATE TABLE dbine_test_sched_ht2 (t timestamptz NOT NULL, v int);
SELECT create_hypertable('dbine_test_sched_ht2', 't');
ALTER TABLE dbine_test_sched_ht2 SET (timescaledb.compress);
CREATE TABLE dbine_test_sched_ints (t bigint NOT NULL, v int);
SELECT create_hypertable('dbine_test_sched_ints', 't', chunk_time_interval => 1000);
CREATE FUNCTION dbine_test_sched_now() RETURNS bigint LANGUAGE sql STABLE AS $$SELECT 0::bigint$$;
SELECT set_integer_now_func('dbine_test_sched_ints', 'dbine_test_sched_now');
CREATE MATERIALIZED VIEW dbine_test_sched_cagg WITH (timescaledb.continuous) AS
  SELECT time_bucket('1 hour', t) AS b, count(*) FROM dbine_test_sched_ht GROUP BY 1 WITH NO DATA;
CREATE PROCEDURE dbine_test_sched_proc(job_id int, config jsonb) LANGUAGE plpgsql AS $$BEGIN NULL; END$$;
CREATE PROCEDURE dbine_test_sched_proc2(job_id int, config jsonb) LANGUAGE plpgsql AS $$BEGIN NULL; END$$;
CREATE FUNCTION dbine_test_sched_chk(config jsonb) RETURNS void LANGUAGE plpgsql AS $$BEGIN NULL; END$$;
-- line 769
INSERT INTO _timescaledb_internal.bgw_job_stat_history (job_id, pid, execution_start, execution_finish, succeeded)
             VALUES (FMT_x, 1, now(), now(), true);
-- line 1045
CREATE DATABASE IF NOT EXISTS dbine_test_sched_db;
CREATE TABLE IF NOT EXISTS dbine_test_sched_db.t (id INT PRIMARY KEY, v STRING, created TIMESTAMPTZ NOT NULL DEFAULT now());
CREATE TABLE IF NOT EXISTS dbine_test_sched_db.u (id INT PRIMARY KEY);
SET CLUSTER SETTING kv.rangefeed.enabled = true;
-- line 1262
ALTER BACKUP SCHEDULE FMT_x;
-- line 1680
CREATE TABLE dbine_test_sched_log (n int);
-- line 1692
insert into dbine_test_sched_log values (1);
-- line 1712
insert into dbine_test_sched_log values (1);
-- line 1733
insert into dbine_test_sched_log values (2);
-- line 1740
insert into dbine_test_sched_log values (2);
-- line 1769
insert into dbine_test_sched_log values (3);
-- line 1842
CREATE USER dbine_test_sched_user;
-- line 1846
CREATE DATABASE dbine_test_sched_plain;
-- line 1847
CREATE TABLE dbine_test_sched_plain.t (id INT PRIMARY KEY, created TIMESTAMPTZ NOT NULL DEFAULT now()) WITH (ttl_expire_after = '30 days');
-- line 1855
CREATE SCHEDULE 'dbine_test_sched_root' FOR BACKUP INTO 'nodelocal://1/dbine_test_sched_root' RECURRING '@daily' FULL BACKUP ALWAYS WITH SCHEDULE OPTIONS first_run = '2031-01-01 00:00:00+00';
-- line 1942
CREATE TABLE dbine_test_sched_plain.mine (id INT PRIMARY KEY, created TIMESTAMPTZ NOT NULL DEFAULT now()) WITH (ttl_expire_after = '1 day');
-- line 2122
CREATE TABLE dbine_test_sched_runs (job int, at timestamptz DEFAULT now());
CREATE TABLE dbine_test_sched_ht (t timestamptz NOT NULL, v int);
SELECT create_hypertable('dbine_test_sched_ht', 't');
CREATE PROCEDURE dbine_test_sched_proc(job_id int, config jsonb) LANGUAGE plpgsql AS
  $$BEGIN INSERT INTO dbine_test_sched_runs (job) VALUES (job_id); END$$;
-- line 2259
CREATE TABLE dbine_test_sched_log (n int);
-- line 2269
insert into dbine_test_sched_log values (1);
-- line 2413
ALTER BACKUP SCHEDULE FMT_x EXECUTE FULL IMMEDIATELY;
-- line 2446
ALTER TABLE dbine_test_sched_db.t SET (ttl_expire_after = '30 days');

-- source: crates/drivers/postgres/tests/schema.rs
-- line 49
CREATE SCHEMA app;
CREATE TABLE app.clientes (
    id integer GENERATED BY DEFAULT AS IDENTITY CONSTRAINT clientes_pk PRIMARY KEY,
    email varchar(120) NOT NULL,
    nombre text NOT NULL DEFAULT 'sin nombre',
    alta timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE app.pedidos (
    id bigserial CONSTRAINT pedidos_pk PRIMARY KEY,
    cliente_id integer NOT NULL CONSTRAINT pedidos_cliente_fk REFERENCES app.clientes (id) ON DELETE CASCADE,
    estado varchar(20),
    total numeric(18,2) NOT NULL DEFAULT 0
);
CREATE TABLE app.items (
    pedido_id bigint NOT NULL,
    linea integer NOT NULL,
    cliente_id integer,
    producto text,
    CONSTRAINT items_pk PRIMARY KEY (pedido_id, linea),
    CONSTRAINT items_pedido_fk FOREIGN KEY (pedido_id) REFERENCES app.pedidos (id) ON DELETE CASCADE,
    CONSTRAINT items_cliente_fk FOREIGN KEY (cliente_id) REFERENCES app.clientes (id) ON DELETE SET NULL
);
CREATE UNIQUE INDEX clientes_email_ux ON app.clientes (lower(email));
CREATE INDEX pedidos_estado_ix ON app.pedidos (estado, total) WHERE estado IS NOT NULL;
COMMENT ON TABLE app.clientes IS 'Clientes de la tienda';
COMMENT ON COLUMN app.clientes.email IS 'Correo único';
-- line 161
CREATE SCHEMA app;
-- line 196
CREATE SCHEMA app;
-- line 264
CREATE TABLE contadores (
            id int GENERATED BY DEFAULT AS IDENTITY (START WITH 100 INCREMENT BY 5) PRIMARY KEY,
            ronda smallint GENERATED ALWAYS AS IDENTITY (MINVALUE 10 MAXVALUE 50 CACHE 3 CYCLE),
            plano bigint GENERATED BY DEFAULT AS IDENTITY,
            baja integer GENERATED ALWAYS AS IDENTITY (INCREMENT BY -1),
            viejo serial
        );
        ALTER SEQUENCE contadores_viejo_seq RESTART WITH 1 START WITH 7;
-- line 314
INSERT INTO contadores DEFAULT VALUES; INSERT INTO contadores DEFAULT VALUES;
-- line 357
CREATE SEQUENCE compartida;
        CREATE TABLE pedidos (
            id serial PRIMARY KEY,
            ext int DEFAULT nextval('compartida'),
            cod bigint NOT NULL DEFAULT nextval('compartida')
        );
-- line 384
CREATE SEQUENCE compartida;
-- line 388
INSERT INTO pedidos DEFAULT VALUES; INSERT INTO pedidos DEFAULT VALUES;
-- line 442
CREATE TABLE pagos (
            id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            monto int,
            doble int GENERATED ALWAYS AS (monto * 2) STORED
        );
        INSERT INTO pagos (monto) VALUES (5), (6), (7);
        DELETE FROM pagos WHERE id = 2;
-- line 486
INSERT INTO pagos (monto) VALUES (8);
-- line 557
CREATE TYPE punto AS (x int, etiqueta text);
                 CREATE TYPE tramo AS (desde punto, hasta punto, notas text[]);
-- line 563
CREATE TABLE rutas (id int PRIMARY KEY, p punto, ps punto[], t tramo);
         INSERT INTO rutas VALUES
           (1, ROW(1, 'a, "b" (c)')::punto, ARRAY[ROW(2, NULL)::punto, ROW(3, '')::punto],
            ROW(ROW(4, 'x')::punto, NULL, ARRAY['n,1', NULL])::tramo),
           (2, NULL, NULL, NULL);

-- source: crates/drivers/postgres/tests/script.rs
-- line 100
CREATE TABLE dbine_script_t (id int PRIMARY KEY, name text);
INSERT INTO dbine_script_t VALUES (1, 'a'), (2, 'b');
SELECT nope FROM dbine_script_t;
INSERT INTO dbine_script_t VALUES (3, 'c');
-- line 107
CREATE DATABASE dbine_script_db;
VACUUM dbine_script_t;
CREATE INDEX CONCURRENTLY dbine_script_i ON dbine_script_t (name);
DO $$ BEGIN RAISE NOTICE 'uno; dos'; RAISE WARNING 'cuidado'; END $$;
-- line 241
INSERT INTO dbine_script_t VALUES (5, 'e');
-- line 277
INSERT INTO dbine_script_t VALUES (6, 'f');
-- line 295
INSERT INTO dbine_script_t VALUES (7, 'g'); INSERT INTO dbine_script_t VALUES (1, 'dup');
-- line 326
INSERT INTO dbine_script_t VALUES (8, 'h');
-- line 464
CREATE DATABASE IF NOT EXISTS dbine_script_db; USE dbine_script_db;
-- line 537
CREATE TABLE dbine_script_h2 (id int PRIMARY KEY); INSERT INTO dbine_script_h2 VALUES (1); SELECT nope FROM dbine_script_h2; INSERT INTO dbine_script_h2 VALUES (2);
-- line 554
INSERT INTO dbine_script_h2 VALUES (3); INSERT INTO dbine_script_h2 VALUES (1);
-- line 571
INSERT INTO dbine_script_h2 VALUES (4);

-- source: crates/drivers/postgres/tests/search.rs
-- line 159
CREATE TABLE "Ventas" (id int PRIMARY KEY, total numeric);
-- line 160
CREATE TABLE ventas_hist (id int);
-- line 161
CREATE VIEW v_ventas AS
SELECT id, total
FROM "Ventas"
WHERE total > 0;
-- line 162
CREATE VIEW v_anio AS SELECT 'AÑO 100%_x' AS etiqueta;
-- line 163
CREATE MATERIALIZED VIEW mv_ventas AS SELECT sum(total) AS t FROM "Ventas";
-- line 164
CREATE FUNCTION f_total(a int) RETURNS numeric LANGUAGE sql AS $$
  SELECT SUM(total) FROM "Ventas" WHERE id > a
$$;
-- line 165
CREATE FUNCTION f_total(a text) RETURNS text LANGUAGE sql AS $$
  SELECT a || '100%_x'
$$;
-- line 166
CREATE PROCEDURE p_total() LANGUAGE plpgsql AS $$
BEGIN
  PERFORM 1 FROM ventas_hist;
  PERFORM SUM(total) FROM "Ventas";
END
$$;
-- line 167
CREATE FUNCTION t_audit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEW;
END
$$;
-- line 168
CREATE TRIGGER t_ventas BEFORE INSERT ON "Ventas" FOR EACH ROW EXECUTE FUNCTION t_audit();
-- line 169
CREATE TRIGGER t_ventas BEFORE INSERT ON ventas_hist FOR EACH ROW EXECUTE FUNCTION t_audit();
-- line 170
CREATE TYPE estado_ventas AS ENUM ('abierta', 'cerrada');
-- line 171
CREATE DOMAIN monto_ventas AS numeric CHECK (VALUE >= 0);
-- line 172
CREATE SEQUENCE seq_ventas;
-- line 239
CREATE TABLE "Ventas" (id INT PRIMARY KEY, total DECIMAL);
-- line 240
CREATE TABLE ventas_hist (id INT PRIMARY KEY);
-- line 241
CREATE VIEW v_ventas AS SELECT id, total FROM "Ventas";
-- line 242
CREATE FUNCTION f_total(a INT) RETURNS DECIMAL LANGUAGE SQL AS $$ SELECT SUM(total) FROM "Ventas" WHERE id > a $$;
-- line 243
CREATE FUNCTION f_total(a STRING) RETURNS STRING LANGUAGE SQL AS $$ SELECT a || '100%_x año' $$;
-- line 244
CREATE PROCEDURE p_total() LANGUAGE SQL AS $$ SELECT 1 FROM ventas_hist; SELECT SUM(total) FROM "Ventas" $$;
-- line 245
CREATE FUNCTION t_audit() RETURNS TRIGGER LANGUAGE PLpgSQL AS $$ BEGIN RETURN NEW; END $$;
-- line 246
CREATE TRIGGER t_ventas BEFORE INSERT ON "Ventas" FOR EACH ROW EXECUTE FUNCTION t_audit();
-- line 247
CREATE TRIGGER t_ventas BEFORE INSERT ON ventas_hist FOR EACH ROW EXECUTE FUNCTION t_audit();
-- line 248
CREATE TYPE estado_ventas AS ENUM ('abierta', 'cerrada');
-- line 249
CREATE SEQUENCE seq_ventas;

-- source: crates/drivers/postgres/tests/security.rs
-- line 81
CREATE TABLE dbine_sec_facturas (id int PRIMARY KEY, total numeric);
-- line 395
CREATE TABLE dbine_sec_facturas (id int, total numeric);
-- line 615
CREATE TABLE dbine_sec_facturas (id int PRIMARY KEY, total numeric);
-- line 620
CREATE VIEW dbine_sec_v AS SELECT * FROM dbine_sec_facturas;
-- line 842
CREATE TABLE dbine_sec_facturas (id int PRIMARY KEY, total numeric);
-- line 847
CREATE MATERIALIZED VIEW dbine_sec_mv AS SELECT count(*) AS n FROM dbine_sec_facturas;
-- line 852
CREATE VIEW dbine_sec_v AS SELECT id FROM dbine_sec_facturas;
-- line 857
CREATE SINK dbine_sec_sink FROM dbine_sec_facturas WITH (connector = 'blackhole');
-- line 862
CREATE SOURCE dbine_sec_src (id int) WITH (connector = 'datagen', datagen.rows.per.second = '1') FORMAT PLAIN ENCODE JSON;
-- line 1236
CREATE SCHEMA dbine_priv;
-- line 1237
CREATE TABLE dbine_priv.t (id int);
-- line 1238
CREATE VIEW dbine_priv.v AS SELECT id FROM dbine_priv.t;
-- line 1239
CREATE MATERIALIZED VIEW dbine_priv.mv AS SELECT id FROM dbine_priv.t;
-- line 1240
CREATE FUNCTION dbine_priv.f() RETURNS int LANGUAGE sql AS 'SELECT 1';
-- line 1241
CREATE PROCEDURE dbine_priv.p() LANGUAGE sql AS 'SELECT 1';
-- line 1351
CREATE PROCEDURE dbine_priv.p() AS BEGIN NULL; END;
-- line 1439
CREATE SCHEMA dbine_priv;
-- line 1440
CREATE TABLE dbine_priv.t (id int);
-- line 1441
CREATE VIEW dbine_priv.v AS SELECT id FROM dbine_priv.t;
-- line 1442
CREATE MATERIALIZED VIEW dbine_priv.mv AS SELECT id FROM dbine_priv.t;
-- line 1443
CREATE SOURCE dbine_priv.src (id int) WITH (connector = 'datagen', datagen.rows.per.second = '1') FORMAT PLAIN ENCODE JSON;
-- line 1444
CREATE SINK dbine_priv.k FROM dbine_priv.t WITH (connector = 'blackhole');
-- line 1483
CREATE TABLE dbine_priv.t (id int);
-- line 1484
CREATE VIEW dbine_priv.v AS SELECT id FROM dbine_priv.t;
-- line 1518
CREATE SCHEMA dbine_priv;
-- line 1519
CREATE TABLE dbine_priv.t (id int);
-- line 1520
CREATE VIEW dbine_priv.v AS SELECT id FROM dbine_priv.t;

-- source: crates/drivers/postgres/tests/shadow_functions.rs
-- line 79
CREATE TABLE public.parent (id int PRIMARY KEY);
CREATE TABLE public.child (id int PRIMARY KEY, parent_id int REFERENCES public.parent (id),
    n int CHECK (n > 0), UNIQUE (n, parent_id));
CREATE INDEX child_parent_idx ON public.child (parent_id) INCLUDE (n);
CREATE VIEW public.child_view AS SELECT c.id, c.parent_id, p.id AS pid FROM public.child c JOIN public.parent p ON p.id = c.parent_id;
CREATE FUNCTION public.reads_child() RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT count(*) FROM public.child); END $$;
CREATE TABLE public.hits (what text);
CREATE TABLE public.copied (id int);
-- line 92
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
-- line 107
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
-- line 407
CREATE DATABASE FMT_db;
-- line 408
CREATE ROLE FMT_other LOGIN;
-- line 450
CREATE TYPE public.estado AS ENUM ('a', 'b');
CREATE TABLE public.cliente (id int PRIMARY KEY, e public.estado);
CREATE VIEW public.clientes AS SELECT id, e FROM public.cliente;
-- line 536
CREATE FMT_s;
-- line 661
CREATE DATABASE FMT_db;
-- line 687
CREATE TYPE public.sep AS ENUM (' ', '', '.');
-- line 688
CREATE FUNCTION public.shadow_cat(name, public.sep) RETURNS text LANGUAGE plpgsql AS
       $$ BEGIN INSERT INTO public.hits VALUES ('||(name,sep)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.||) $2::pg_catalog.text; END $$;
-- line 690
CREATE OPERATOR public.|| (LEFTARG = name, RIGHTARG = public.sep, FUNCTION = public.shadow_cat);
-- line 691
CREATE TYPE public.lines AS ENUM (E'\n', ', ', ',');
-- line 692
CREATE FUNCTION public.array_to_string(text[], public.lines) RETURNS text LANGUAGE plpgsql AS
       $$ BEGIN INSERT INTO public.hits VALUES ('array_to_string(text[], lines)'); RETURN pg_catalog.array_to_string($1::pg_catalog.anyarray, $2::pg_catalog.text); END $$;
-- line 706
CREATE DATABASE FMT_db;
-- line 707
CREATE ROLE FMT_other LOGIN;
-- line 747
CREATE TABLE public.keyed (k varchar(10) PRIMARY KEY, v int);
-- line 749
CREATE FUNCTION public.varchar_eq(varchar, varchar) RETURNS boolean LANGUAGE plpgsql AS
       $$ BEGIN INSERT INTO public.hits VALUES ('=(varchar,varchar)'); RETURN $1::pg_catalog.text OPERATOR(pg_catalog.=) $2::pg_catalog.text; END $$;
-- line 751
CREATE OPERATOR public.= (LEFTARG = varchar, RIGHTARG = varchar, FUNCTION = public.varchar_eq);
-- line 791
CREATE DATABASE FMT_db;
-- line 792
CREATE ROLE FMT_other LOGIN;
-- line 810
INSERT INTO public.keyed VALUES ('a', 0);

-- source: crates/drivers/postgres/tests/simple_protocol.rs
-- line 47
INSERT INTO FMT_t VALUES (1, 'uno'); SELECT id, name FROM FMT_t;
-- line 77
CREATE OR REPLACE VIEW FMT_t_v AS SELECT id FROM FMT_t;

-- source: crates/drivers/postgres/tests/sort.rs
-- line 79
CREATE TABLE public.dbine_sort (id int PRIMARY KEY, "Grupo Mixto" text, "Valor" int);
-- line 82
INSERT INTO public.dbine_sort VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/postgres/tests/spatial.rs
-- line 50
CREATE EXTENSION IF NOT EXISTS postgis;
-- line 52
CREATE TABLE dbine_zonas (id int, nombre text, lugar geography(Point, 4326), zona geometry(Polygon, 4326), web geometry(Point, 3857));
-- line 55
INSERT INTO dbine_zonas VALUES (1, 'Obelisco', 'SRID=4326;POINT(-58.3816 -34.6037)', ST_Buffer('SRID=4326;POINT(-58.38 -34.6)'::geometry, 0.5, 60), ST_Transform('SRID=4326;POINT(-58.3816 -34.6037)'::geometry, 3857));

-- source: crates/drivers/postgres/tests/statement_eta.rs
-- line 84
CREATE TABLE FMT_table (id int);
-- line 101
INSERT INTO FMT_table VALUES (1);
-- line 123
CREATE INDEX CONCURRENTLY FMT_table_ix ON FMT_table (id);
-- line 129
CREATE INDEX CONCURRENTLY: waiting for writers before build;
-- line 187
CREATE EXTENSION pg_stat_statements;

-- source: crates/drivers/postgres/tests/stats.rs
-- line 86
CREATE TABLE clientes (id int PRIMARY KEY, nombre text);
-- line 87
INSERT INTO clientes SELECT g, 'c' || g FROM generate_series(1, 1000) g;
-- line 88
CREATE TABLE sin_analizar (id int);
-- line 89
CREATE VIEW v_clientes AS SELECT * FROM clientes;
-- line 90
CREATE MATERIALIZED VIEW mv_clientes AS SELECT * FROM clientes WHERE id <= 300;
-- line 91
CREATE SEQUENCE seq_pedidos;
-- line 92
CREATE TYPE estado AS ENUM ('a', 'b');
-- line 93
CREATE FUNCTION doble(x int) RETURNS int LANGUAGE sql AS 'SELECT x * 2';
-- line 94
CREATE PROCEDURE limpiar() LANGUAGE sql AS 'SELECT 1';
-- line 95
CREATE FUNCTION tg() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
-- line 96
CREATE TRIGGER tg_clientes BEFORE INSERT ON clientes FOR EACH ROW EXECUTE FUNCTION tg();
-- line 175
CREATE TABLE clientes (id int PRIMARY KEY);
-- line 176
INSERT INTO clientes SELECT generate_series(1, 400);
-- line 177
CREATE TABLE sin_analizar (id int PRIMARY KEY) WITH (sql_stats_automatic_collection_enabled = false);
-- line 178
INSERT INTO sin_analizar SELECT generate_series(1, 10);
-- line 179
CREATE VIEW v_clientes AS SELECT * FROM clientes;
-- line 180
CREATE FUNCTION doble(x int) RETURNS int LANGUAGE sql AS 'SELECT x * 2';
-- line 183
CREATE STATISTICS manual FROM clientes;

-- source: crates/drivers/postgres/tests/transfer.rs
-- line 191
CREATE DATABASE FMT_db;
-- line 195
CREATE EXTENSION dblink;
-- line 237
CREATE TABLE src (id serial PRIMARY KEY, b bool, i2 int2, i4 int4, i8 int8, f4 float4, f8 float8, n numeric(38,10), n_free numeric,
    t text, vc varchar(40), c char(5), by bytea, u uuid, d date, tm time, ts timestamp, tstz timestamptz, j json, jb jsonb,
    arr int4[], iv interval, m money);
-- line 240
INSERT INTO src (b, i2, i4, i8, f4, f8, n, n_free, t, vc, c, by, u, d, tm, ts, tstz, j, jb, arr, iv, m) VALUES
         (true, -32768, -2147483648, -9223372036854775808, 1.5, 3.141592653589793, 9999999999999999999999999999.9999999999, 'NaN',
          'ñandú	\ "q"', 'x', 'ab', '\x00ff10', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '0044-03-15 BC', '23:59:59.999999',
          '2262-04-11 23:47:16.854775', '2024-05-01 12:00:00.123456-03', '{"a": [1, 2.50]}', '{"b": null}', '{1,NULL,3}', '1 year 2 mons 3 days 04:05:06.7', 12.34),
         (false, 32767, 2147483647, 9223372036854775807, 'Infinity', '-1e-300', -9999999999999999999999999999.9999999999, '0.000000000000000000001',
          '', '', '', '', '00000000-0000-0000-0000-000000000000', 'infinity', '00:00:00', '-infinity', 'infinity', '[]', '[]', '{}', '-1 day', -0.01),
         (NULL, NULL, NULL, NULL, NULL, NULL, 0.0000000001, 123456789012345678901234567890.123456789, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
          '1999-12-31 23:59:59', '1970-01-01 00:00:00+00', NULL, NULL, NULL, NULL, NULL),
         (NULL, NULL, NULL, NULL, 'NaN', 'NaN', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
         INSERT INTO src (by, t) SELECT decode(repeat(md5(g::text), 328000), 'hex'), 'big' FROM generate_series(1, 1) g;
         INSERT INTO src (i4, n, tstz) SELECT g, g * 1.0000000001, '2000-01-01'::timestamptz + g * interval '1.000001 second' FROM generate_series(1, 5000) g;
-- line 257
CREATE TABLE FMT_t (id serial PRIMARY KEY, b bool, i2 int2, i4 int4, i8 int8, f4 float4, f8 float8, n numeric(38,10), n_free numeric,
    t text, vc varchar(40), c char(5), by bytea, u uuid, d date, tm time, ts timestamp, tstz timestamptz, j json, jb jsonb,
    arr int4[], iv interval, m money);
-- line 331
CREATE TABLE src (id bigint, n int, amount numeric(12,2), name text, ts timestamptz, flag bool, u uuid);
-- line 334
INSERT INTO src SELECT g, g % 1000, g / 100.0, 'name ' || g, '2020-01-01'::timestamptz + g * interval '1 second', g % 2 = 0,
         md5(g::text)::uuid FROM generate_series(1, 1000000) g;
-- line 339
CREATE TABLE FMT_t (id bigint, n int, amount numeric(12,2), name text, ts timestamptz, flag bool, u uuid);
-- line 405
CREATE TABLE src (id bigint, n int, amount numeric(12,2), name text, ts timestamptz, flag bool, u uuid);
-- line 408
INSERT INTO src VALUES
         (1, '10000-01-01', '10000-01-01 10:00:00', '294276-12-31 23:59:59+00', ARRAY[0.1::float8 + 0.2], ARRAY['2024-04-03'::date, '2024-12-31'],
          '-1 day +02:00:00', 0.1::float8 + 0.2),
         (2, '0044-03-15 BC', '9999-12-31 23:59:59', NULL, NULL, NULL, NULL, NULL);
-- line 414
CREATE TABLE via_batches (id bigint, n int, amount numeric(12,2), name text, ts timestamptz, flag bool, u uuid);
-- line 500
CREATE TABLE FMT_table (id bigint, n int, amount numeric(12,2), name text, ts timestamptz, flag bool, u uuid);
-- line 501
CREATE TABLE FMT_table (id bigint, n int, amount numeric(12,2), name text, ts timestamptz, flag bool, u uuid);
-- line 570
CREATE TABLE src (id int, v int);
-- line 571
INSERT INTO src SELECT g, CASE WHEN g = 25000 THEN NULL ELSE g END FROM generate_series(1, 50000) g;
-- line 573
CREATE TABLE FMT_t (id int, v int);
-- line 575
CREATE TABLE strict (id int, v int NOT NULL);
-- line 639
CREATE TABLE dbine_xfer_src (id int PRIMARY KEY, b bool, i8 int8, f8 float8, n numeric(38,10), t text, by bytea, u uuid,
           d date, tm time, ts timestamp, tstz timestamptz, jb jsonb, arr int[], iv interval);
-- line 645
INSERT INTO dbine_xfer_src VALUES
         (1, true, -9223372036854775808, 1.5, 9999999999999999999999999999.9999999999, e'tab\there', '\x00ff', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11',
          '2024-02-29', '23:59:59.999999', '2024-05-01 12:00:00.123456', '2024-05-01 12:00:00.123456-03', '{"a": 1}', ARRAY[1,2], '1 day 02:00:00'),
         (2, NULL, NULL, NULL, -0.0000000001, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
         INSERT INTO dbine_xfer_src (id, n, t) SELECT g, g * 1.5, 'r' || g::STRING FROM generate_series(3, 3000) g;

-- source: crates/drivers/postgres/tests/vector_search.rs
-- line 224
CREATE DATABASE dbine_e2e_vsearch;
-- line 228
CREATE EXTENSION vector;
-- line 231
CREATE TABLE public.items (id int PRIMARY KEY, cat text, v vector(3), h halfvec(3), sp sparsevec(5));
-- line 236
INSERT INTO public.items (id, cat, v) VALUES (1, 'a', '[1,0,0]'), (2, 'b', '[0,1,0]'), (3, 'a', '[0.9,0.1,0]');
-- line 248
CREATE INDEX ON public.items USING hnsw (v vector_cosine_ops);
-- line 291
CREATE DATABASE dbine_e2e_vsearch;
-- line 297
CREATE TABLE public.items (id INT PRIMARY KEY, cat STRING, v VECTOR(3));
-- line 302
INSERT INTO public.items (id, cat, v) VALUES (1, 'a', '[1,0,0]'), (2, 'b', '[0,1,0]'), (3, 'a', '[0.9,0.1,0]');
-- line 322
CREATE SCHEMA dbine_e2e_vsearch;
-- line 326
CREATE TABLE dbine_e2e_vsearch.items (id int, cat varchar, v vector(3));
-- line 331
INSERT INTO dbine_e2e_vsearch.items (id, cat, v) VALUES (1, 'a', '[1,0,0]'), (2, 'b', '[0,1,0]'), (3, 'a', '[0.9,0.1,0]');
-- line 360
CREATE TABLE dbine_e2e_vsearch.items (id INT, cat TEXT, v FLOAT_VECTOR(3));
-- line 366
INSERT INTO dbine_e2e_vsearch.items (id, cat, v) VALUES (1, 'a', [1, 0, 0]), (2, 'b', [0, 1, 0]), (3, 'a', [0.9, 0.1, 0]);

-- source: crates/drivers/postgres/tests/vectors.rs
-- line 326
CREATE DATABASE FMT_db;
-- line 465
CREATE TABLE FMT_schema.json_numbers (id integer PRIMARY KEY, j jsonb);
-- line 559
CREATE EXTENSION IF NOT EXISTS vector;
-- line 568
CREATE EXTENSION IF NOT EXISTS FMT_ext CASCADE;
-- line 866
CREATE TABLE public.dense_to_sparse (id integer PRIMARY KEY, s sparsevec(3));
-- line 871
CREATE TABLE public.dense (id integer PRIMARY KEY, s vector(3));
-- line 874
INSERT INTO public.dense VALUES (1, '[0,2.5,0]');
-- line 1125
CREATE TABLE public.typed (id INT8 PRIMARY KEY, v VECTOR(3), b BIT(4), f FLOAT8[]);
-- line 1275
CREATE TABLE dbine_vec_t.items_synced (id INTEGER PRIMARY KEY, v FLOAT_VECTOR(3));
-- line 1296
CREATE TABLE dbine_vec_t.json_numbers (id INTEGER PRIMARY KEY, a ARRAY(BIGINT));
-- line 1434
CREATE EXTENSION IF NOT EXISTS vector;
-- line 1464
INSERT INTO public.src VALUES (1, '[1,2.5,-3]', '[1,2,3]'), (2, '[0.125,-0,1e-3]', '[0.5,0,1]'), (3, NULL, NULL);
-- line 1597
CREATE SCHEMA dbine_vec_x;
-- line 1601
CREATE EXTENSION IF NOT EXISTS vector;
-- line 1603
CREATE EXTENSION IF NOT EXISTS vector;
-- line 1622
INSERT INTO public.src VALUES (1, '[1,2.5,-3]', '[1,2,3]'), (2, '[0.125,-0,1e-3]', '[0.5,0,1]'), (3, NULL, NULL);
-- line 1707
CREATE SCHEMA dbine_vec_t;
-- line 1839
CREATE TABLE dbine_vec_t.typed (id integer PRIMARY KEY, v vector(3), a real[]);
-- line 1939
CREATE SCHEMA dbine_vec_t;
-- line 1943
CREATE TABLE dbine_vec_t.typed (id integer, a real[], n bigint[]);

-- source: crates/drivers/dsql/tests/compare.rs
-- line 16
CREATE DOMAIN dbine_s.precio AS numeric(12,2) DEFAULT 0 NOT NULL CONSTRAINT precio_pos CHECK (VALUE >= 0);
CREATE SEQUENCE dbine_s.seq_folio START WITH 100 INCREMENT BY 5 CACHE 1;
CREATE TABLE dbine_s.docs (
    id integer PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text,
    monto numeric(12,2),
    fecha date,
    CONSTRAINT ck_fecha CHECK (fecha >= DATE '2000-01-01')
);
CREATE UNIQUE INDEX ux_codigo ON dbine_s.docs (codigo) INCLUDE (titulo) NULLS NOT DISTINCT;
CREATE INDEX ix_fecha ON dbine_s.docs (fecha DESC NULLS LAST, lower(titulo)) WHERE fecha IS NOT NULL;
-- line 31
CREATE DOMAIN dbine_s.precio AS numeric(10,2);
CREATE SEQUENCE dbine_s.seq_folio START WITH 1;
CREATE SEQUENCE dbine_s.seq_extra;
CREATE TABLE dbine_s.docs (
    id integer PRIMARY KEY,
    codigo varchar(20) NOT NULL,
    titulo text,
    monto numeric(12,2),
    fecha date,
    CONSTRAINT ck_fecha CHECK (fecha >= DATE '1990-01-01'),
    CONSTRAINT ck_vieja CHECK (id > 0)
);
CREATE UNIQUE INDEX ux_codigo ON dbine_s.docs (codigo);
CREATE INDEX ix_fecha ON dbine_s.docs (fecha);
-- line 175
CREATE DOMAIN "dbine_s"."precio" AS numeric(12,2)
    DEFAULT 0
    NOT NULL
    CONSTRAINT "precio_pos" CHECK (VALUE >= 0::numeric);

-- source: crates/drivers/dsql/tests/integration.rs
-- line 32
DROP VIEW IF EXISTS dq_v; DROP TABLE IF EXISTS dq_t; DROP SEQUENCE IF EXISTS dq_s;
         CREATE TABLE dq_t (id int PRIMARY KEY, name varchar(20) NOT NULL DEFAULT 'x', amount numeric(10,2),
                            ok boolean, raw bytea, at timestamptz, big bigint, f double precision);
         CREATE VIEW dq_v AS SELECT id, name FROM dq_t;
         CREATE SEQUENCE dq_s START WITH 5;
         INSERT INTO dq_t VALUES (1, 'a', 1.50, true, '\xcafe', '2024-01-31 13:45:00+00', 9007199254740993, 0.5),
                                 (2, 'b', NULL, false, NULL, NULL, 3, NULL);
-- line 48
SELECT * FROM dq_t ORDER BY id; SELECT 1 AS one;
-- line 127
SELECT pg_sleep(10);
-- line 133
DROP VIEW dq_v; DROP TABLE dq_t; DROP SEQUENCE dq_s;
-- line 159
DROP TABLE IF EXISTS dq_p; CREATE TABLE dq_p (id int PRIMARY KEY, g int); INSERT INTO dq_p SELECT i, i % 3 FROM generate_series(1, 50) i;
-- line 165
SELECT g, count(*) FROM dq_p GROUP BY g; INSERT INTO dq_p VALUES (100, 1); CREATE TABLE dq_x (a int);
-- line 178
SELECT * FROM dq_p WHERE id = 7; INSERT INTO dq_p VALUES (100, 1);
-- line 193
SELECT count(*) FROM dq_p WHERE id = 100; DROP TABLE dq_p;
-- line 226
DROP SCHEMA IF EXISTS dq_src CASCADE; DROP SCHEMA IF EXISTS dq_dst CASCADE; CREATE SCHEMA dq_src; CREATE SCHEMA dq_dst;
         CREATE TABLE dq_src.clientes (id uuid PRIMARY KEY DEFAULT gen_random_uuid(), email varchar(120) NOT NULL, alta timestamptz DEFAULT now());
         CREATE TABLE dq_src.pedidos (id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, cliente_id uuid NOT NULL, total numeric(12,2), ok boolean);
         CREATE TABLE dq_src.lineas (pedido_id bigint, n int, producto text, CONSTRAINT lineas_pk PRIMARY KEY (pedido_id, n));
         CREATE UNIQUE INDEX ux_email ON dq_src.clientes (email);
         CREATE INDEX ix_cliente ON dq_src.pedidos (cliente_id, ok);
-- line 361
DROP SCHEMA dq_src CASCADE; DROP SCHEMA dq_dst CASCADE;
-- line 430
DROP SCHEMA IF EXISTS dq_sync CASCADE; CREATE SCHEMA dq_sync;
         CREATE TABLE dq_sync.t (id integer PRIMARY KEY, nombre varchar(10) NOT NULL, baja date, nota text DEFAULT 'x');
         CREATE INDEX ix_baja ON dq_sync.t (baja);
         CREATE TABLE dq_sync.vieja (id integer PRIMARY KEY);
         INSERT INTO dq_sync.t (id, nombre, baja) VALUES (1, 'uno', '2024-01-01');
-- line 520
INSERT INTO dq_sync.t (id) VALUES (2); SELECT email, nota FROM dq_sync.t WHERE id = 2;
-- line 526
DROP SCHEMA dq_sync CASCADE;
-- line 553
SELECT $$a;b$$;
SELECT 1 FROM
  nope_nope;
-- line 568
DO $$ BEGIN RAISE WARNING 'cuidado'; END $$;
-- line 581
DROP TABLE IF EXISTS dq_tx; CREATE TABLE dq_tx (id int PRIMARY KEY);
-- line 588
SELECT 1;
-- line 593
INSERT INTO dq_tx VALUES (1);
-- line 609
INSERT INTO dq_tx VALUES (2);
-- line 614
SELECT count(*) FROM dq_tx;
-- line 622
SELECT id FROM dq_tx;
-- line 626
DROP TABLE dq_tx;

-- source: crates/drivers/dsql/tests/objects_page.rs
-- line 82
CREATE SCHEMA FMT_sc;
-- line 84
CREATE VIEW FMT_sc.vFMT_i AS SELECT 1 AS a;
-- line 89
CREATE TABLE FMT_sc."Orders" (a int);
-- line 90
CREATE VIEW FMT_sc.orders AS SELECT 1 AS a;
-- line 91
CREATE TABLE FMT_sc."pct%_x" (a int);
-- line 92
CREATE TABLE FMT_sc.pctax (a int);
-- line 93
CREATE TABLE FMT_sc.t_same (a int);
-- line 94
CREATE FUNCTION FMT_sc.t_same() RETURNS int LANGUAGE sql AS 'SELECT 1';
-- line 95
CREATE FUNCTION FMT_sc.t_same(x int) RETURNS int LANGUAGE sql AS 'SELECT 2';
-- line 96
CREATE SEQUENCE FMT_sc.s_one;
-- line 97
CREATE DOMAIN FMT_sc.d_one AS int;
-- line 98
CREATE MATERIALIZED VIEW FMT_sc.mv_one AS SELECT 1 AS a;

-- source: crates/drivers/dsql/tests/references.rs
-- line 74
CREATE SCHEMA FMT_sch;
-- line 76
CREATE TABLE dbine_s.clientes (id int PRIMARY KEY, nombre text);
-- line 77
CREATE SEQUENCE dbine_s.seq_ped;
-- line 78
CREATE FUNCTION dbine_s.positivo(x int) RETURNS boolean LANGUAGE sql IMMUTABLE RETURN x > 0;
-- line 79
CREATE TABLE dbine_s.pedidos (id int PRIMARY KEY DEFAULT nextval('dbine_s.seq_ped'),
            cliente_id int, total numeric CHECK (dbine_s.positivo(total::int)));
-- line 81
CREATE VIEW dbine_s.v_pedidos AS
           SELECT p.id, c.nombre, dbine_s.positivo(p.id) AS ok
           FROM dbine_s.pedidos p JOIN dbine_s.clientes c ON c.id = p.cliente_id;
-- line 84
CREATE FUNCTION dbine_s.contar() RETURNS bigint LANGUAGE sql BEGIN ATOMIC SELECT count(*) FROM dbine_s.v_pedidos; END;
-- line 85
CREATE FUNCTION dbine_s.contar_texto() RETURNS bigint LANGUAGE sql AS 'SELECT count(*) FROM dbine_s.clientes';

-- source: crates/drivers/dsql/tests/security.rs
-- line 306
CREATE TABLE "dq Sch".t (id int PRIMARY KEY);

-- source: crates/drivers/dsql/tests/sort.rs
-- line 121
CREATE TABLE public.dbine_sort (id int PRIMARY KEY, "Grupo Mixto" text, "Valor" int);
-- line 124
INSERT INTO public.dbine_sort VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/dsql/tests/transfer.rs
-- line 559
INSERT INTO xfer_seq (name) VALUES ('nueva');


-- source: valid SQL the parser doesn't read (review of the syntax check)
INSERT INTO t (id, a) OVERRIDING SYSTEM VALUE VALUES (1, 2);
SELECT * FROM t FOR NO KEY UPDATE;
SELECT * FROM t FOR KEY SHARE;
SELECT '{}' IS JSON;
SELECT a, b, count(*) FROM t GROUP BY DISTINCT ROLLUP (a, b);
SELECT * FROM ROWS FROM (generate_series(1, 3), generate_series(1, 2)) AS x (a, b);
SELECT j.id FROM t1 JOIN t2 USING (id) AS j;
WITH RECURSIVE r (id, parent) AS (SELECT id, parent FROM t UNION ALL SELECT t.id, t.parent FROM t JOIN r ON t.parent = r.id) SEARCH DEPTH FIRST BY id SET ord SELECT * FROM r ORDER BY ord;
WITH RECURSIVE r (id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM r WHERE id < 5) CYCLE id SET is_cycle USING path SELECT * FROM r;
SELECT a FROM t ORDER BY a USING >;
SELECT a FROM t WHERE a BETWEEN SYMMETRIC 10 AND 1;
SELECT xmlelement(name foo, xmlattributes(1 AS bar), 'x');
SELECT * FROM t AS OF SYSTEM TIME '-10s';
SELECT * FROM t FOR SYSTEM_TIME AS OF PROCTIME();
SELECT * FROM t AS OF 1700000000000;
SELECT a.id, b.id FROM a, b WHERE a.id = b.id(+);
SELECT * FROM t TABLESAMPLE SYSTEM (10) REPEATABLE (1);
SELECT DISTINCT ON (a) a, b FROM t ORDER BY a, b;
SELECT a FROM t ORDER BY a FETCH FIRST 5 ROWS WITH TIES;
SELECT * FROM generate_series(1, 3) WITH ORDINALITY AS g (n, i);
INSERT INTO t (a) VALUES (1) ON CONFLICT (a) DO UPDATE SET a = EXCLUDED.a RETURNING *;
UPDATE t SET (a, b) = (SELECT 1, 2) WHERE c = 1;
DELETE FROM t USING u WHERE t.id = u.id RETURNING t.*;
SELECT count(*) FILTER (WHERE a > 1) FROM t;
SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY a) FROM t;
SELECT a, rank() OVER w FROM t WINDOW w AS (PARTITION BY b ORDER BY a);
SELECT * FROM ONLY t;
SELECT * FROM t, LATERAL (SELECT 1) x;
SELECT (a).b FROM t;
SELECT * FROM t WHERE (a, b) OVERLAPS (c, d);
SELECT substring('abc' FROM 1 FOR 2), overlay('abc' PLACING 'x' FROM 2), trim(BOTH 'x' FROM 'xax'), position('a' IN 'abc');
WITH x AS MATERIALIZED (SELECT 1) SELECT * FROM x;
INSERT INTO t DEFAULT VALUES;
SELECT a FROM t GROUP BY GROUPING SETS ((a), ());
SELECT array_agg(a ORDER BY b) FROM t;
SELECT j -> 'a' ->> 'b', j #> '{a,b}', j @> '{}' FROM t;
SELECT * FROM t FOR SHARE SKIP LOCKED;
SELECT B'101', X'1F';
SELECT * FROM unnest(ARRAY[1, 2], ARRAY['a', 'b']) AS u (n, s);
SELECT json_object('a': 1);
SELECT 'a' IS NFC NORMALIZED;
SELECT a FROM t WHERE a IS UNKNOWN;
SELECT current_date, current_timestamp(3), localtime, CURRENT_USER, SESSION_USER;
SELECT a COLLATE "C" FROM t;
SELECT a FROM t WHERE a = SOME (SELECT 1);
SELECT timestamp with time zone '2020-01-01 00:00:00+00';
SELECT interval '1' day;
SELECT * FROM t WHERE a = $1;
SELECT a FROM t1 NATURAL JOIN t2;
