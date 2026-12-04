-- source: crates/drivers/databricks/tests/functions.rs
-- line 43
CREATE OR REPLACE TEMPORARY FUNCTION dbine_fn_it(x INT) RETURNS INT RETURN x * 2;

-- source: crates/drivers/databricks/tests/references.rs
-- line 68
CREATE SCHEMA FMT_schema;
         CREATE TABLE FMT_schema.orders (id INT NOT NULL, total DECIMAL(10, 2), CONSTRAINT orders_pk PRIMARY KEY (id));
         CREATE TABLE FMT_schema.lines (id INT, order_id INT, CONSTRAINT lines_fk FOREIGN KEY (order_id) REFERENCES FMT_schema.orders (id));
         CREATE VIEW FMT_schema.v AS SELECT o.id, o.total FROM FMT_catalog.FMT_schema.orders o;
         CREATE FUNCTION FMT_schema.order_count() RETURNS INT RETURN (SELECT COUNT(*) FROM FMT_catalog.FMT_schema.orders);
         CREATE TABLE FMT_schema.copy AS SELECT * FROM FMT_catalog.FMT_schema.orders;

-- source: crates/drivers/databricks/tests/transfer.rs
-- line 143
CREATE TABLE dbine_transfer_test (id BIGINT, big BIGINT, f DOUBLE, d DECIMAL(24,4), b BOOLEAN, s STRING, bin BINARY,
             dt DATE, ts TIMESTAMP, ntz TIMESTAMP_NTZ, arr ARRAY<INT>, m MAP<INT,STRING>,
             iv INTERVAL DAY TO SECOND, st STRUCT<t: TIMESTAMP>);
-- line 229
CREATE TABLE dbine_transfer_test_fail (id BIGINT);
-- line 296
CREATE TABLE FMT_name (mb MAP<BINARY, INT>, md MAP<DATE, INT>);
-- line 301
INSERT INTO FMT_name VALUES (map(X'FF00', 1), map(DATE'2024-01-31', 2));
-- line 365
CREATE TABLE FMT_name (id BIGINT, s STRING);

