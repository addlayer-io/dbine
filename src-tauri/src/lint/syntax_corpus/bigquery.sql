-- source: crates/drivers/bigquery/tests/integration.rs
-- line 41
DROP TABLE IF EXISTS ds1.people;
-- line 44
CREATE TABLE ds1.people (id INT64 NOT NULL, name STRING, score FLOAT64, tags ARRAY<STRING>, addr STRUCT<city STRING, zip INT64>, ts TIMESTAMP);
-- line 53
INSERT INTO ds1.people (id, name, score, tags, addr, ts) VALUES (1, 'ana', 1.5, ['a', 'b'], STRUCT('Rosario', 2000), TIMESTAMP '2024-01-31 13:45:00 UTC'), (2, 'bob', NULL, [], NULL, NULL), (3, 'cy', 2.0, NULL, NULL, NULL);
-- line 134
DROP TABLE IF EXISTS ds1.plans_t;
-- line 136
CREATE TABLE ds1.plans_t (id INT64, g INT64);
-- line 141
SELECT g, COUNT(*) FROM ds1.plans_t GROUP BY g; INSERT INTO ds1.plans_t VALUES (1, 1); CREATE TABLE ds1.nope (a INT64);
-- line 150
SELECT COUNT(*) FROM ds1.plans_t;
-- line 161
INSERT INTO ds1.plans_t VALUES (1, 1), (2, 1);
-- line 172
SELECT g, COUNT(*) AS n FROM ds1.plans_t GROUP BY g;
-- line 214
CREATE TABLE clientes (id INT64 NOT NULL OPTIONS(description='clave'), nombre STRING(80), PRIMARY KEY (id) NOT ENFORCED) OPTIONS(description='Clientes');
         CREATE TABLE pedidos (id INT64, cliente_id INT64, creado DATE, estado STRING DEFAULT 'nuevo', PRIMARY KEY (id) NOT ENFORCED) PARTITION BY creado CLUSTER BY cliente_id;
         CREATE TABLE lineas (pedido_id INT64, n INT64, precio NUMERIC, tags ARRAY<STRING>, extra STRUCT<a INT64, b STRING>);
         CREATE VIEW v AS SELECT * FROM clientes;
-- line 337
SELECT nombre FROM ddl_dst.clientes ORDER BY id;
-- line 366
DROP TABLE mon_t;
-- line 367
CREATE TABLE mon_t (id INT64); SELECT 1;
-- line 434
SELECT 1 AS FMT_marker;
-- line 463
DROP TABLE IF EXISTS ds1.sync_t;
-- line 465
CREATE TABLE ds1.sync_t (id INT64 NOT NULL, nombre STRING(10) NOT NULL, baja DATE, monto INT64);
-- line 467
INSERT INTO ds1.sync_t (id, nombre, baja, monto) VALUES (1, 'uno', DATE '2024-01-01', 5);

-- source: crates/drivers/bigquery/tests/scheduler.rs
-- line 286
CREATE SCHEMA `FMT_ds` OPTIONS(location = 'FMT_location');

-- source: crates/drivers/bigquery/tests/security.rs
-- line 41
CREATE TABLE sec_t (id INT64);

-- source: crates/drivers/bigquery/tests/sort.rs
-- line 122
CREATE TABLE ds1.dbine_sort (id INT64, `Grupo Mixto` STRING, `Valor` INT64);
-- line 125
INSERT INTO ds1.dbine_sort (id, `Grupo Mixto`, `Valor`) VALUES (1, 'b', 10), (2, 'a', 5), (3, 'b', 30), (4, 'a', 20), (5, 'c', 1), (6, 'a', 15);

-- source: crates/drivers/bigquery/tests/stats.rs
-- line 38
CREATE TABLE ds1.st_t (id INT64);
-- line 42
INSERT INTO ds1.st_t (id) VALUES (1), (2), (3);

-- source: crates/drivers/bigquery/tests/transfer.rs
-- line 130
CREATE TABLE ds1.xfer_types (id INT64, big INT64, f FLOAT64, inf FLOAT64, n NUMERIC, bn BIGNUMERIC, ok BOOL, s STRING, b BYTES, d DATE, tm TIME, dt DATETIME, ts TIMESTAMP, j JSON, g GEOGRAPHY, arr ARRAY<INT64>, st STRUCT<x INT64, y STRING>);
-- line 260
CREATE TABLE ds1.xfer_big (id INT64, name STRING, amount NUMERIC, ts TIMESTAMP, flag BOOL, f FLOAT64, b BYTES);
-- line 346
CREATE TABLE ds1.xfer_rules (id INT64, s STRING, b BYTES, d DATE, dt DATETIME);

-- source: crates/drivers/bigquery/tests/vector_search.rs
-- line 141
CREATE TABLE ds1.dbine_e2e_vsearch_items (id INT64, cat STRING, v ARRAY<FLOAT64>);
-- line 146
INSERT INTO ds1.dbine_e2e_vsearch_items VALUES (1, 'a', [1.0, 0.0, 0.0]), (2, 'b', [0.0, 1.0, 0.0]), (3, 'a', [0.9, 0.1, 0.0]), (4, 'b', NULL);

-- source: crates/drivers/bigquery/tests/vectors.rs
-- line 171
CREATE VECTOR INDEX `vec_docs_emb` ON `ds1`.`vec_docs` (`emb`) STORING (`kind`) OPTIONS (distance_type = 'COSINE', index_type = 'IVF', ivf_options = '{"num_lists":100}');

